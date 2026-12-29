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
use crate::features::Route;
use crate::platform::wayland_activation::ActivationToken;
use crate::shell::ctx::AppCtx;
use crate::shell::pillar::PillarEvent;
use crate::shell::routing;

pub(crate) const OWNER: &str = "notifications";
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
}

impl State {
    /// Rate-limits and raises `toast`; does nothing, not even consuming the limiter, when
    /// system notifications are off.
    pub fn notify(
        &mut self,
        toast: &Toast,
        now: Instant,
        enabled: bool,
    ) -> Task<crate::shell::Message> {
        if !enabled {
            return Task::none();
        }
        if self.limiter.admit(now) == Admission::Show {
            return raise(toast.clone());
        }
        Task::none()
    }

    fn flush_summary(&mut self, now: Instant, enabled: bool) -> Task<crate::shell::Message> {
        match self.limiter.take_summary(now) {
            Some(count) if enabled => raise(Toast::summary(count)),
            _ => Task::none(),
        }
    }
}

/// Raises the toast on a blocking worker so the native call never stalls the UI thread.
fn raise(toast: Toast) -> Task<crate::shell::Message> {
    Task::future(raise_blocking(toast, Notifier::show)).discard()
}

async fn raise_blocking<F>(toast: Toast, show: F)
where
    F: FnOnce(&Toast) -> Result<(), String> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || show(&toast)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            HostLog::record(format_args!("notifications: failed to show toast: {error}"));
        }
        Err(error) => {
            HostLog::record(format_args!("notifications: toast worker failed: {error}"));
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Pillar(PillarEvent),
    Activated(Option<Route>),
    /// [`Message::Activated`] by a click the desktop sent an activation token with.
    ActivatedWithToken(Option<Route>, ActivationToken),
    Tick(Instant),
}

/// Runs once after the shell context exists.
pub fn init(ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    subscribe(ctx);
    Task::none()
}

fn subscribe(ctx: &mut AppCtx) {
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
        Bridge::subscription().map(|activation| match activation.token {
            Some(token) => Message::ActivatedWithToken(activation.target, token),
            None => Message::Activated(activation.target),
        }),
    ];
    if state.subscription.is_none() || state.limiter.has_pending() {
        subscriptions.push(iced::time::every(TICK).map(Message::Tick));
    }
    Subscription::batch(subscriptions)
}

pub fn update(message: Message, ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    match message {
        Message::Pillar(event) => {
            if ctx.notifications.subscription == Some(event.subscription) {
                return on_pillar_data(&event.data, ctx);
            }
            Task::none()
        }
        Message::Activated(target) => open(target, None, ctx),
        Message::ActivatedWithToken(target, token) => open(target, Some(token), ctx),
        Message::Tick(now) => {
            subscribe(ctx);
            let enabled = ctx.ui.system_notifications;
            ctx.notifications.flush_summary(now, enabled)
        }
    }
}

fn on_pillar_data(data: &Value, ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    let Some(notification) = parse_notification(data) else {
        return Task::none();
    };
    let enabled = ctx.ui.system_notifications;
    ctx.notifications
        .notify(&Toast::alert(&notification), Instant::now(), enabled)
}

/// Shows the main window for a clicked notification and goes to its target.
fn open(
    target: Option<Route>,
    token: Option<ActivationToken>,
    ctx: &AppCtx,
) -> Task<crate::shell::Message> {
    let navigate = activation_navigation(target, ctx.ui.click_target, ctx.route);
    Task::done(crate::shell::Message::show_main(token)).chain(Task::done(navigate))
}

/// An explicit target wins; otherwise the configured click target decides.
fn activation_navigation(
    target: Option<Route>,
    click_target: ClickTarget,
    current: Route,
) -> crate::shell::Message {
    target.map_or_else(
        || routing::click_navigation(click_target, current),
        crate::shell::Message::NavigateFresh,
    )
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
            let _ = state.notify(&toast, now, false);
        }
        assert!(!state.limiter.has_pending());
        assert_eq!(state.limiter.admit(now), Admission::Show);
    }

    #[tokio::test]
    async fn raise_blocking_does_not_block_the_caller_runtime() {
        let started = Instant::now();
        let slow = tokio::spawn(raise_blocking(Toast::summary(1), |_| {
            std::thread::sleep(Duration::from_millis(400));
            Ok(())
        }));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(started.elapsed() < Duration::from_millis(300));
        assert!(!slow.is_finished());
        slow.await.expect("worker joins");
    }

    #[test]
    fn activation_without_a_target_follows_the_click_target() {
        use crate::shell::Message as Shell;
        assert!(matches!(
            activation_navigation(None, ClickTarget::Events, Route::About),
            Shell::NavigateFresh(Route::Events)
        ));
        assert!(matches!(
            activation_navigation(None, ClickTarget::LastView, Route::Network),
            Shell::Navigate(Route::Network)
        ));
    }

    #[test]
    fn activation_with_a_target_ignores_the_click_target() {
        use crate::shell::Message as Shell;
        assert!(matches!(
            activation_navigation(Some(Route::Alerts), ClickTarget::Events, Route::About),
            Shell::NavigateFresh(Route::Alerts)
        ));
    }
}
