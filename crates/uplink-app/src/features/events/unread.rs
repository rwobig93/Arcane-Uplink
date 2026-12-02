//! App-level event wiring that runs whether or not the Events page is open: the per-user unread
//! count behind the tray and sidebar badges, and desktop toasts for `Criticality::Event` rows.

use serde_json::Value;
use uplink_proto::client::ConnectionStatus;
use uplink_proto::events::{Criticality, Event, EventRecord, Topic, PILLAR};

use super::client::StreamMessage;
use crate::features::Route;
use crate::platform::notifications::{Toast, ToastKind};
use crate::shell::ctx::AppCtx;

/// Owner of the tray badge's unread-count subscription.
pub const UNREAD_OWNER: &str = "events-unread";

/// Opens a subscription to an events topic. The router re-routes it when the agent connection
/// flips, so one call per launch is enough; `None` means it has to be retried.
pub fn subscribe(ctx: &AppCtx, owner: &str, topic: &Topic) -> Option<u64> {
    let topic = serde_json::to_value(topic).ok()?;
    // Subscriptions spawn onto the runtime; this can run on a thread outside it.
    let _guard = ctx.runtime.enter();
    ctx.host.subscribe(owner, PILLAR, topic).ok()
}

/// What one unread-count subscription message means for the badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeChange {
    Count(u32),
    /// The count is unknown (stream degraded or failed).
    Clear,
}

/// Tracks the current user's unread count for the tray and sidebar badges.
#[derive(Debug, Default)]
pub struct UnreadWatch {
    subscription: Option<u64>,
}

impl UnreadWatch {
    pub fn is_subscribed(&self) -> bool {
        self.subscription.is_some()
    }

    /// Subscribes if that has not succeeded yet.
    pub fn ensure_subscribed(ctx: &mut AppCtx) {
        if ctx.tray.unread_watch().subscription.is_none() {
            let id = subscribe(ctx, UNREAD_OWNER, &Topic::UnreadCount);
            ctx.tray.unread_watch_mut().subscription = id;
        }
    }

    pub fn owns(&self, subscription: u64) -> bool {
        self.subscription == Some(subscription)
    }

    /// Interprets one serialised pillar message of the unread subscription.
    pub fn change(data: &Value) -> Option<BadgeChange> {
        match StreamMessage::parse(data) {
            StreamMessage::Event(Event::UnreadCount(count)) => Some(BadgeChange::Count(count)),
            StreamMessage::Degraded(_) | StreamMessage::Error(_) => Some(BadgeChange::Clear),
            StreamMessage::Event(_) | StreamMessage::Ignored => None,
        }
    }

    /// Applies a pillar message to the badge slot.
    pub fn apply(data: &Value, ctx: &mut AppCtx) {
        match Self::change(data) {
            Some(BadgeChange::Count(count)) if is_connected(ctx) => {
                ctx.sidebar.events_unread = count;
            }
            Some(BadgeChange::Clear) => ctx.sidebar.events_unread = 0,
            _ => {}
        }
    }

    /// Clears the badge while the agent is unreachable. On reconnect the router re-opens the
    /// subscription, which reports the current count first.
    pub fn reconcile(ctx: &mut AppCtx) {
        if !is_connected(ctx) {
            ctx.sidebar.events_unread = 0;
        }
    }
}

fn is_connected(ctx: &AppCtx) -> bool {
    matches!(ctx.connection, ConnectionStatus::Connected { .. })
}

/// Subscription handle for the event stream that feeds desktop toasts.
#[derive(Debug, Default)]
pub struct EventToasts {
    subscription: Option<u64>,
}

impl EventToasts {
    pub fn is_subscribed(&self) -> bool {
        self.subscription.is_some()
    }

    pub fn owns(&self, subscription: u64) -> bool {
        self.subscription == Some(subscription)
    }

    pub fn set_subscription(&mut self, id: Option<u64>) {
        self.subscription = id;
    }

    /// The toast for one serialised stream message. Alert rows are excluded because the agent
    /// already toasts them through the alerts pillar.
    pub fn toast_for(data: &Value) -> Option<Toast> {
        match StreamMessage::parse(data) {
            StreamMessage::Event(Event::Appended(record)) => toast_for_record(&record),
            _ => None,
        }
    }
}

fn toast_for_record(record: &EventRecord) -> Option<Toast> {
    (record.criticality == Criticality::Event).then(|| Toast {
        title: record.title.clone(),
        body: record.summary.clone(),
        kind: ToastKind::Event,
        target: Some(Route::Events),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uplink_proto::events::EventKind;

    fn appended(criticality: Criticality) -> Value {
        let record = EventRecord {
            id: 1,
            ts_unix_ms: 0,
            kind: EventKind::DeviceAdded,
            criticality,
            title: "USB drive connected".into(),
            summary: "Kingston".into(),
            details: None,
            source_ref: None,
            dedup_key: None,
            read: false,
            fields: Vec::new(),
            path: None,
        };
        json!({"kind": "event", "data": Event::Appended(record)})
    }

    #[test]
    fn unread_messages_update_the_badge() {
        let count = json!({"kind": "event", "data": Event::UnreadCount(12)});
        assert_eq!(UnreadWatch::change(&count), Some(BadgeChange::Count(12)));
        let degraded = json!({"kind": "degraded", "reason": "x"});
        assert_eq!(UnreadWatch::change(&degraded), Some(BadgeChange::Clear));
        assert_eq!(UnreadWatch::change(&json!({"kind": "other"})), None);
    }

    #[test]
    fn event_rows_toast_once_and_alert_rows_never() {
        let toast = EventToasts::toast_for(&appended(Criticality::Event)).expect("toast");
        assert_eq!(toast.kind, ToastKind::Event);
        assert_eq!(toast.target, Some(Route::Events));
        assert_eq!(toast.title, "USB drive connected");
        assert!(EventToasts::toast_for(&appended(Criticality::Alert)).is_none());
        assert!(EventToasts::toast_for(&appended(Criticality::Log)).is_none());
    }

    #[test]
    fn badge_follows_count_and_clears_on_disconnect() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        ctx.connection = ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "t".into(),
        };
        let count = json!({"kind": "event", "data": Event::UnreadCount(12)});
        UnreadWatch::apply(&count, &mut ctx);
        assert_eq!(ctx.sidebar.events_unread, 12);
        ctx.connection = ConnectionStatus::Connecting { attempt: 1 };
        UnreadWatch::reconcile(&mut ctx);
        assert_eq!(ctx.sidebar.events_unread, 0);
        UnreadWatch::apply(&count, &mut ctx);
        assert_eq!(ctx.sidebar.events_unread, 0);
    }
}
