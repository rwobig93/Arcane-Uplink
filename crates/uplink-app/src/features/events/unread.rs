//! App-level event wiring that runs whether or not the Events page is open: the per-user unread
//! count behind the tray and sidebar badges, and desktop toasts for `Criticality::Event` rows.

use uplink_proto::client::ConnectionStatus;
use uplink_proto::events::{Criticality, Event, EventRecord, Topic, PILLAR};

use super::client::StreamMessage;
use crate::features::Route;
use crate::platform::notifications::{Toast, ToastKind};
use crate::shell::ctx::AppCtx;

/// Opens a subscription to an events topic. The router re-routes it when the agent connection
/// flips, so one call per launch is enough; `None` means it failed and has to be retried.
pub fn subscribe(ctx: &AppCtx, owner: &str, topic: &Topic) -> Option<u64> {
    let topic = match serde_json::to_value(topic) {
        Ok(topic) => topic,
        Err(error) => {
            tracing::warn!(%error, owner, "could not encode the events subscription topic");
            return None;
        }
    };
    // Subscriptions spawn onto the runtime; this can run on a thread outside it.
    let _guard = ctx.runtime.enter();
    match ctx.host.subscribe(owner, PILLAR, topic) {
        Ok(id) => Some(id),
        Err(error) => {
            tracing::warn!(?error, owner, "events subscription failed");
            None
        }
    }
}

/// What one unread-count subscription message means for the badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeChange {
    Count(u32),
    /// The count is unknown (stream degraded or failed).
    Clear,
}

/// Keeps the tray and sidebar badges in step with the current user's unread count.
#[derive(Debug, Default)]
pub struct UnreadWatch;

impl UnreadWatch {
    /// Interprets one unread-subscription message.
    pub fn change(message: &StreamMessage) -> Option<BadgeChange> {
        match message {
            StreamMessage::Event(Event::UnreadCount(count)) => Some(BadgeChange::Count(*count)),
            StreamMessage::Degraded(_) | StreamMessage::Error(_) => Some(BadgeChange::Clear),
            StreamMessage::Event(_) | StreamMessage::Ignored => None,
        }
    }

    /// Applies an unread-subscription message to the badge slot.
    pub fn apply(message: &StreamMessage, ctx: &mut AppCtx) {
        Self::set(Self::change(message), ctx);
    }

    /// Applies a freshly read count to the badge slot.
    pub fn set(change: Option<BadgeChange>, ctx: &mut AppCtx) {
        match change {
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

/// The desktop toast for one event stream message. Alert rows are excluded because the agent
/// already toasts them through the alerts pillar.
pub fn event_toast(message: &StreamMessage) -> Option<Toast> {
    match message {
        StreamMessage::Event(Event::Appended(record)) => toast_for_record(record),
        _ => None,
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
    use serde_json::{json, Value};
    use uplink_proto::events::EventKind;

    fn appended(criticality: Criticality) -> StreamMessage {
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
        StreamMessage::Event(Event::Appended(record))
    }

    #[test]
    fn unread_messages_update_the_badge() {
        let count = StreamMessage::Event(Event::UnreadCount(12));
        assert_eq!(UnreadWatch::change(&count), Some(BadgeChange::Count(12)));
        let degraded = StreamMessage::Degraded("x".into());
        assert_eq!(UnreadWatch::change(&degraded), Some(BadgeChange::Clear));
        let other: Value = json!({"kind": "other"});
        assert_eq!(UnreadWatch::change(&StreamMessage::parse(&other)), None);
    }

    #[test]
    fn event_rows_toast_once_and_alert_rows_never() {
        let toast = event_toast(&appended(Criticality::Event)).expect("toast");
        assert_eq!(toast.kind, ToastKind::Event);
        assert_eq!(toast.target, Some(Route::Events));
        assert_eq!(toast.title, "USB drive connected");
        assert!(event_toast(&appended(Criticality::Alert)).is_none());
        assert!(event_toast(&appended(Criticality::Log)).is_none());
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
        let count = StreamMessage::Event(Event::UnreadCount(12));
        UnreadWatch::apply(&count, &mut ctx);
        assert_eq!(ctx.sidebar.events_unread, 12);
        ctx.connection = ConnectionStatus::Connecting { attempt: 1 };
        UnreadWatch::reconcile(&mut ctx);
        assert_eq!(ctx.sidebar.events_unread, 0);
        UnreadWatch::apply(&count, &mut ctx);
        assert_eq!(ctx.sidebar.events_unread, 0);
    }
}
