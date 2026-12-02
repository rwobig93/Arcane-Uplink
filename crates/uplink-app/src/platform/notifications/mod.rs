//! Platform integration: desktop notifications.
//!
//! Agent toasts arrive on the alerts pillar (`Topic::Toasts`), pass the burst limiter and are
//! raised natively. A click shows the main window and navigates to the toast's target, or to
//! the configured click target.

mod bridge;
mod limiter;
mod toast;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

use std::time::{Duration, Instant};

use iced::{Subscription, Task};
use serde_json::Value;
use uplink_host::hostlog::HostLog;
use uplink_proto::alerts;

pub use self::limiter::{Admission, BurstLimiter};
pub use self::toast::{parse_notification, Toast, ToastKind};

use self::bridge::Bridge;
use crate::config::ClickTarget;
use crate::features::events::unread::{self, EventToasts};
use crate::features::Route;
use crate::shell::ctx::AppCtx;
use crate::shell::pillar::PillarEvent;
use crate::shell::routing;

const OWNER: &str = "notifications";
const EVENT_TOASTS_OWNER: &str = "events-toasts";
/// Poll interval for retrying the subscription and for flushing the burst summary.
const TICK: Duration = Duration::from_secs(5);

/// Raises native notifications.
pub struct Notifier;

impl Notifier {
    pub fn show(toast: &Toast) -> Result<(), String> {
        #[cfg(windows)]
        let result = windows::show(toast);
        #[cfg(target_os = "linux")]
        let result = linux::show(toast);
        #[cfg(not(any(windows, target_os = "linux")))]
        let result = {
            let _ = toast;
            Err("notifications are only implemented for Windows and Linux".to_owned())
        };
        result
    }
}

/// Owned state, stored in `AppCtx`.
#[derive(Debug, Default)]
pub struct State {
    subscription: Option<u64>,
    failure_logged: bool,
    limiter: BurstLimiter,
    event_toasts: EventToasts,
}

impl State {
    /// Rate-limits and raises `toast`; does nothing, not even consuming the limiter, when
    /// system notifications are off.
    pub fn notify(&mut self, toast: &Toast, now: Instant, enabled: bool) {
        if !enabled {
            return;
        }
        if self.limiter.admit(now) == Admission::Show {
            raise(toast);
        }
    }

    fn flush_summary(&mut self, now: Instant, enabled: bool) {
        if let Some(count) = self.limiter.take_summary(now) {
            if enabled {
                raise(&Toast::summary(count));
            }
        }
    }
}

fn raise(toast: &Toast) {
    if let Err(error) = Notifier::show(toast) {
        HostLog::record(format_args!("notifications: failed to show toast: {error}"));
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Pillar(PillarEvent),
    Activated(Option<Route>),
    Tick(Instant),
}

/// Runs once after the shell context exists.
pub fn init(ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    subscribe(ctx);
    Task::none()
}

fn subscribe(ctx: &mut AppCtx) {
    if !ctx.notifications.event_toasts.is_subscribed() {
        let id = unread::subscribe(
            ctx,
            EVENT_TOASTS_OWNER,
            &uplink_proto::events::Topic::Stream,
        );
        ctx.notifications.event_toasts.set_subscription(id);
    }
    if ctx.notifications.subscription.is_some() {
        return;
    }
    let Ok(topic) = serde_json::to_value(alerts::Topic::Toasts) else {
        return;
    };
    // Subscriptions spawn onto the runtime; this can run on a thread outside it.
    let _guard = ctx.runtime.enter();
    // The router re-routes the subscription itself when the agent connects or drops.
    match ctx.host.subscribe(OWNER, alerts::PILLAR, topic) {
        Ok(id) => ctx.notifications.subscription = Some(id),
        Err(error) if !ctx.notifications.failure_logged => {
            ctx.notifications.failure_logged = true;
            HostLog::record(format_args!(
                "notifications: toast subscription failed, retrying: {error:?}"
            ));
        }
        Err(_) => {}
    }
}

pub fn subscription(ctx: &AppCtx) -> Subscription<Message> {
    let state = &ctx.notifications;
    let mut subscriptions = vec![
        ctx.pillars.subscription_for(OWNER).map(Message::Pillar),
        ctx.pillars
            .subscription_for(EVENT_TOASTS_OWNER)
            .map(Message::Pillar),
        Bridge::subscription().map(|activation| Message::Activated(activation.target)),
    ];
    if state.subscription.is_none()
        || !state.event_toasts.is_subscribed()
        || state.limiter.has_pending()
    {
        subscriptions.push(iced::time::every(TICK).map(Message::Tick));
    }
    Subscription::batch(subscriptions)
}

pub fn update(message: Message, ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    match message {
        Message::Pillar(event) => {
            if ctx.notifications.subscription == Some(event.subscription) {
                on_pillar_data(&event.data, ctx);
            } else if ctx.notifications.event_toasts.owns(event.subscription) {
                if let Some(toast) = EventToasts::toast_for(&event.data) {
                    let enabled = ctx.ui.system_notifications;
                    ctx.notifications.notify(&toast, Instant::now(), enabled);
                }
            }
            Task::none()
        }
        Message::Activated(target) => {
            let route = activation_route(target, ctx.ui.click_target, ctx.route);
            Task::done(crate::shell::Message::ShowMain)
                .chain(Task::done(crate::shell::Message::Navigate(route)))
        }
        Message::Tick(now) => {
            subscribe(ctx);
            let enabled = ctx.ui.system_notifications;
            ctx.notifications.flush_summary(now, enabled);
            Task::none()
        }
    }
}

fn on_pillar_data(data: &Value, ctx: &mut AppCtx) {
    if let Some(notification) = parse_notification(data) {
        let enabled = ctx.ui.system_notifications;
        ctx.notifications
            .notify(&Toast::alert(&notification), Instant::now(), enabled);
    }
}

/// An explicit target wins; otherwise the configured click target decides.
fn activation_route(target: Option<Route>, click_target: ClickTarget, current: Route) -> Route {
    target.unwrap_or_else(|| routing::click_route(click_target, current))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_notifications_do_not_consume_the_limiter() {
        let mut state = State::default();
        let now = Instant::now();
        let toast = Toast::summary(1);
        for _ in 0..(limiter::BURST_LIMIT * 2) {
            state.notify(&toast, now, false);
        }
        assert!(!state.limiter.has_pending());
        assert_eq!(state.limiter.admit(now), Admission::Show);
    }

    #[test]
    fn activation_without_a_target_follows_the_click_target() {
        assert_eq!(
            activation_route(None, ClickTarget::Events, Route::About),
            Route::Events
        );
        assert_eq!(
            activation_route(None, ClickTarget::LastView, Route::Network),
            Route::Network
        );
    }

    #[test]
    fn activation_with_a_target_ignores_the_click_target() {
        assert_eq!(
            activation_route(Some(Route::Alerts), ClickTarget::Events, Route::About),
            Route::Alerts
        );
    }
}
