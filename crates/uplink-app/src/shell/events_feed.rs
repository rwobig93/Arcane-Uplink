//! The app's shared events subscription pair (`Stream` and `UnreadCount`); the overview opens its own `Stream` for its recent list.
//!
//! The shell opens both once; the Events page, desktop toasts and the unread badge read from
//! here instead of subscribing themselves. The router re-routes the subscriptions when the agent
//! connection flips, so they are never reopened on reconnect - only retried if opening failed.

use iced::futures::{stream, Stream, StreamExt};
use iced::{Subscription, Task};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::events::Topic;

use super::ctx::AppCtx;
use super::features::Features;
use super::pillar::PillarEvent;
use crate::features::events::unread::{self, UnreadWatch};
use crate::features::events::{EventsClient, StreamMessage};
use crate::features::{events, FeatureMessage};

pub(crate) const OWNER: &str = "events-feed";

/// One message of the shared events subscriptions as consumers see it.
#[derive(Debug, Clone, PartialEq)]
pub enum FeedEvent {
    /// A message of the event stream (appended rows, read-state changes).
    Stream(StreamMessage),
    /// A message of the unread-count subscription.
    Unread(StreamMessage),
    /// Messages were dropped; consumers reload what they show.
    Resync,
}

#[derive(Debug, Clone)]
pub enum Message {
    Pillar(PillarEvent),
    /// The agent connection came up (`true`) or went away.
    Connection(bool),
    UnreadLoaded(Result<u32, events::Failure>),
}

/// Subscription ids of the shared pair, stored in `AppCtx`.
#[derive(Debug, Default)]
pub struct EventsFeed {
    stream: Option<u64>,
    unread: Option<u64>,
}

impl EventsFeed {
    /// Opens whichever subscription is not open yet; a failure is logged and retried on the next
    /// connection change.
    pub fn ensure_subscribed(ctx: &mut AppCtx) {
        if ctx.events_feed.stream.is_none() {
            ctx.events_feed.stream = unread::subscribe(ctx, OWNER, &Topic::Stream);
        }
        if ctx.events_feed.unread.is_none() {
            ctx.events_feed.unread = unread::subscribe(ctx, OWNER, &Topic::UnreadCount);
        }
    }

    #[cfg(test)]
    pub(super) fn unread_subscription(&self) -> Option<u64> {
        self.unread
    }

    fn classify(&self, event: &PillarEvent) -> Option<FeedEvent> {
        if event.is_resync() {
            return Some(FeedEvent::Resync);
        }
        let message = || StreamMessage::parse(&event.data);
        if self.stream == Some(event.subscription) {
            Some(FeedEvent::Stream(message()))
        } else if self.unread == Some(event.subscription) {
            Some(FeedEvent::Unread(message()))
        } else {
            None
        }
    }
}

/// Runs once after the shell context exists.
pub fn init(ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    EventsFeed::ensure_subscribed(ctx);
    Task::none()
}

pub fn subscription(ctx: &AppCtx) -> Subscription<Message> {
    let connected = matches!(ctx.connection, ConnectionStatus::Connected { .. });
    Subscription::run_with(connected, connection_changes)
}

/// Applies `message`; feed events reach the Events feature in `features` directly.
pub fn update(
    message: Message,
    ctx: &mut AppCtx,
    features: &mut Features,
) -> Task<crate::shell::Message> {
    match message {
        Message::Pillar(event) => match ctx.events_feed.classify(&event) {
            Some(feed_event) => dispatch(feed_event, ctx, features),
            None => Task::none(),
        },
        Message::Connection(_) => {
            EventsFeed::ensure_subscribed(ctx);
            Task::none()
        }
        Message::UnreadLoaded(result) => {
            if let Ok(count) = result {
                UnreadWatch::set(Some(unread::BadgeChange::Count(count)), ctx);
            }
            Task::none()
        }
    }
}

fn dispatch(
    event: FeedEvent,
    ctx: &mut AppCtx,
    features: &mut Features,
) -> Task<crate::shell::Message> {
    let mut tasks = Vec::new();
    match &event {
        FeedEvent::Stream(message) => {
            if let Some(toast) = unread::event_toast(message) {
                let enabled = ctx.ui.system_notifications;
                tasks.push(
                    ctx.notifications
                        .notify(&toast, std::time::Instant::now(), enabled),
                );
            }
        }
        FeedEvent::Unread(message) => UnreadWatch::apply(message, ctx),
        FeedEvent::Resync => {
            let client = EventsClient::new(ctx.host.clone());
            tasks.push(
                Task::perform(client.unread_count(), Message::UnreadLoaded)
                    .map(crate::shell::Message::EventsFeed),
            );
        }
    }
    tasks.push(features.update(FeatureMessage::Events(events::Message::Feed(event)), ctx));
    Task::batch(tasks)
}

/// Emits the connection state once when the subscription starts and again whenever it flips.
fn connection_changes(connected: &bool) -> impl Stream<Item = Message> + use<> {
    stream::once(std::future::ready(Message::Connection(*connected))).chain(stream::pending())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_proto::events::Event;

    use super::*;

    fn feed() -> EventsFeed {
        EventsFeed {
            stream: Some(1),
            unread: Some(2),
        }
    }

    fn count(subscription: u64) -> PillarEvent {
        PillarEvent {
            subscription,
            data: json!({"kind": "event", "data": Event::UnreadCount(3)}),
        }
    }

    #[test]
    fn messages_are_tagged_by_subscription() {
        let counted = StreamMessage::Event(Event::UnreadCount(3));
        assert_eq!(
            feed().classify(&count(1)),
            Some(FeedEvent::Stream(counted.clone()))
        );
        assert_eq!(feed().classify(&count(2)), Some(FeedEvent::Unread(counted)));
        assert_eq!(feed().classify(&count(9)), None);
    }

    #[test]
    fn a_lag_marker_becomes_a_resync() {
        assert_eq!(
            feed().classify(&PillarEvent::resync()),
            Some(FeedEvent::Resync)
        );
    }
}
