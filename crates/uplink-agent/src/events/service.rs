//! [`EventsService`]: the `events` pillar over IPC.
//!
//! Every request and subscription is bound to the caller's [`UserKey`],
//! derived from the connection's peer credentials. `Topic::UnreadCount`
//! subscriptions each recompute their own user's count when the hub's
//! generation changes and send only real changes, so marking read for one
//! user sends nothing to another.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;
use tokio::time::Instant;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::events::{
    Command, ConfigureCommand, Event, ReadCommand, Response, Topic, MAX_MARK_READ_IDS,
};

use super::hub::EventsHub;
use super::UserKey;
use crate::dispatch::{PillarService, RequestContext};

/// Upper bound on kinds in one list filter.
pub const MAX_LIST_KINDS: usize = 64;

/// Unread count updates are sent at most this often per subscription.
pub const UNREAD_COUNT_MIN_INTERVAL: Duration = Duration::from_millis(250);

const SUBSCRIPTION_BUFFER: usize = 16;

pub struct EventsService {
    hub: Arc<EventsHub>,
}

impl EventsService {
    pub fn new(hub: Arc<EventsHub>) -> Self {
        Self { hub }
    }

    fn bad_request(message: String) -> RemoteError {
        RemoteError::new(ErrorCode::BadRequest, message)
    }

    /// Appended events, plus `ReadStateChanged` when `user` changes read
    /// state from any session.
    fn stream(hub: &EventsHub, user: UserKey) -> mpsc::Receiver<Event> {
        let mut appended = hub.subscribe_stream();
        let mut read_changes = hub.subscribe_read_changes();
        let (tx, rx) = mpsc::channel(SUBSCRIPTION_BUFFER);
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    () = tx.closed() => break,
                    record = appended.recv() => match record {
                        Ok(record) => Event::Appended(record),
                        Err(RecvError::Lagged(skipped)) => {
                            tracing::debug!(skipped, "events stream subscriber lagged");
                            continue;
                        }
                        Err(RecvError::Closed) => break,
                    },
                    changed = read_changes.recv() => match changed {
                        Ok(changed) if changed == user => Event::ReadStateChanged,
                        Ok(_) => continue,
                        // A missed notification may have been this user's.
                        Err(RecvError::Lagged(_)) => Event::ReadStateChanged,
                        Err(RecvError::Closed) => break,
                    },
                };
                if tx.send(event).await.is_err() {
                    break;
                }
            }
        });
        rx
    }

    /// `user`'s unread count now, then each change, at most once per
    /// [`UNREAD_COUNT_MIN_INTERVAL`]. Ends when the receiver is dropped.
    fn unread_count(hub: Arc<EventsHub>, user: UserKey) -> mpsc::Receiver<Event> {
        let mut generation = hub.subscribe_generation();
        let (tx, rx) = mpsc::channel(SUBSCRIPTION_BUFFER);
        tokio::spawn(async move {
            let mut last_sent = None;
            loop {
                generation.borrow_and_update();
                let checked_at = Instant::now();
                match hub.unread_count(&user) {
                    Ok(count) if last_sent != Some(count) => {
                        if tx.send(Event::UnreadCount(count)).await.is_err() {
                            break;
                        }
                        last_sent = Some(count);
                    }
                    Ok(_) => {}
                    Err(err) => tracing::warn!(%user, err = %err.message, "unread count failed"),
                }
                tokio::select! {
                    () = tx.closed() => break,
                    changed = generation.changed() => if changed.is_err() { break },
                }
                // Changes arriving while this waits collapse into one recount.
                tokio::select! {
                    () = tx.closed() => break,
                    () = tokio::time::sleep_until(checked_at + UNREAD_COUNT_MIN_INTERVAL) => {}
                }
            }
        });
        rx
    }
}

#[async_trait]
impl PillarService for EventsService {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        ctx: &RequestContext,
    ) -> Result<Response, RemoteError> {
        let user = UserKey::of(&ctx.peer);
        self.hub.ensure_user(&user).await?;
        match command {
            Command::Read(ReadCommand::List(query)) => {
                if query.kinds.len() > MAX_LIST_KINDS {
                    return Err(Self::bad_request(format!(
                        "at most {MAX_LIST_KINDS} kinds may be listed, got {}",
                        query.kinds.len()
                    )));
                }
                Ok(Response::Events(self.hub.list(&user, &query)?))
            }
            Command::Read(ReadCommand::UnreadCount) => {
                Ok(Response::UnreadCount(self.hub.unread_count(&user)?))
            }
            Command::Read(ReadCommand::Settings) => Ok(Response::Settings(self.hub.settings())),
            Command::Configure(ConfigureCommand::MarkRead { ids }) => {
                if ids.len() > MAX_MARK_READ_IDS {
                    return Err(Self::bad_request(format!(
                        "at most {MAX_MARK_READ_IDS} ids may be marked at once, got {}",
                        ids.len()
                    )));
                }
                self.hub.mark_read(&user, ids).await?;
                Ok(Response::Ack)
            }
            Command::Configure(ConfigureCommand::MarkAllRead { up_to_id }) => {
                self.hub.mark_all_read(&user, up_to_id).await?;
                Ok(Response::Ack)
            }
            Command::Configure(ConfigureCommand::SetSettings(settings)) => {
                let stored = self.hub.set_settings(settings).await?;
                tracing::info!(peer = %ctx.peer, "event settings changed over ipc");
                Ok(Response::Settings(stored))
            }
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let user = UserKey::of(&ctx.peer);
        self.hub.ensure_user(&user).await?;
        Ok(match topic {
            Topic::Stream => Self::stream(&self.hub, user),
            Topic::UnreadCount => Self::unread_count(self.hub.clone(), user),
        })
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::{EventKind, EventListQuery, EventSettings};
    use uplink_proto::query::TimeRange;
    use uplink_proto::transport::{PeerCredentials, UnixPeer, WindowsPeer};

    use super::super::hub::test_support::{draft, Fixture};
    use super::*;

    const WAIT: Duration = Duration::from_secs(5);
    /// Longer than [`UNREAD_COUNT_MIN_INTERVAL`] plus a store round trip.
    const QUIET: Duration = Duration::from_millis(800);

    fn windows_user(sid: &str) -> RequestContext {
        RequestContext {
            peer: PeerCredentials::Windows(WindowsPeer {
                pid: 1,
                user_sid: sid.into(),
                is_local_system: false,
                is_elevated_admin: false,
                is_interactive: true,
            }),
            protocol_version: 1,
        }
    }

    fn unix_user(uid: u32) -> RequestContext {
        RequestContext {
            peer: PeerCredentials::Unix(UnixPeer {
                pid: Some(1),
                uid,
                gid: uid,
                process_start_time: None,
            }),
            protocol_version: 1,
        }
    }

    async fn service() -> (Fixture, EventsService) {
        let fixture = Fixture::open().await;
        let service = EventsService::new(fixture.hub.clone());
        (fixture, service)
    }

    async fn unread(service: &EventsService, ctx: &RequestContext) -> u32 {
        match service
            .handle(Command::Read(ReadCommand::UnreadCount), ctx)
            .await
            .expect("count")
        {
            Response::UnreadCount(count) => count,
            other => panic!("unexpected {other:?}"),
        }
    }

    async fn configure(
        service: &EventsService,
        ctx: &RequestContext,
        command: ConfigureCommand,
    ) -> Result<Response, RemoteError> {
        service.handle(Command::Configure(command), ctx).await
    }

    async fn next(rx: &mut mpsc::Receiver<Event>) -> Event {
        tokio::time::timeout(WAIT, rx.recv())
            .await
            .expect("event in time")
            .expect("subscription open")
    }

    async fn assert_quiet(rx: &mut mpsc::Receiver<Event>) {
        if let Ok(event) = tokio::time::timeout(QUIET, rx.recv()).await {
            panic!("expected nothing, got {event:?}");
        }
    }

    #[tokio::test]
    async fn an_event_is_unread_for_every_user_and_is_published() {
        let (fixture, service) = service().await;
        let (alice, bob) = (windows_user("S-1-5-21-1-1001"), unix_user(1000));
        assert_eq!(unread(&service, &alice).await, 0);
        assert_eq!(unread(&service, &bob).await, 0);
        let mut stream = service.subscribe(Topic::Stream, &alice).await.expect("sub");

        let record = fixture
            .hub
            .record(draft(EventKind::InstallAdded))
            .await
            .expect("stored");

        assert_eq!(next(&mut stream).await, Event::Appended(record));
        assert_eq!(unread(&service, &alice).await, 1);
        assert_eq!(unread(&service, &bob).await, 1);
    }

    #[tokio::test]
    async fn a_first_contact_user_starts_with_nothing_unread() {
        let (fixture, service) = service().await;
        fixture
            .hub
            .record(draft(EventKind::DeviceAdded))
            .await
            .expect("stored before the user ever connected");
        assert_eq!(unread(&service, &unix_user(1001)).await, 0);
    }

    #[tokio::test]
    async fn users_have_independent_counts_and_subscriptions() {
        let (fixture, service) = service().await;
        let (alice, bob) = (
            windows_user("S-1-5-21-1-1001"),
            windows_user("S-1-5-21-1-1002"),
        );
        let mut alice_count = service
            .subscribe(Topic::UnreadCount, &alice)
            .await
            .expect("alice");
        let mut bob_count = service
            .subscribe(Topic::UnreadCount, &bob)
            .await
            .expect("bob");
        let mut bob_stream = service.subscribe(Topic::Stream, &bob).await.expect("bob");
        assert_eq!(next(&mut alice_count).await, Event::UnreadCount(0));
        assert_eq!(next(&mut bob_count).await, Event::UnreadCount(0));

        let record = fixture
            .hub
            .record(draft(EventKind::InstallUpdated))
            .await
            .expect("stored");
        assert_eq!(next(&mut alice_count).await, Event::UnreadCount(1));
        assert_eq!(next(&mut bob_count).await, Event::UnreadCount(1));
        assert_eq!(next(&mut bob_stream).await, Event::Appended(record.clone()));

        configure(
            &service,
            &alice,
            ConfigureCommand::MarkRead {
                ids: vec![record.id],
            },
        )
        .await
        .expect("mark");
        assert_eq!(next(&mut alice_count).await, Event::UnreadCount(0));
        assert_quiet(&mut bob_count).await;
        assert_quiet(&mut bob_stream).await;
        assert_eq!(unread(&service, &bob).await, 1);

        let listed = match service
            .handle(
                Command::Read(ReadCommand::List(EventListQuery::new(
                    TimeRange::new(0, i64::MAX),
                    10,
                ))),
                &bob,
            )
            .await
            .expect("list")
        {
            Response::Events(records) => records,
            other => panic!("unexpected {other:?}"),
        };
        assert!(!listed[0].read, "alice's read is not bob's");
    }

    #[tokio::test]
    async fn mark_all_read_publishes_zero_to_every_session_of_that_user() {
        let (fixture, service) = service().await;
        let alice = unix_user(1000);
        let mut first = service
            .subscribe(Topic::UnreadCount, &alice)
            .await
            .expect("ui");
        let mut second = service
            .subscribe(Topic::UnreadCount, &alice)
            .await
            .expect("second session");
        let mut stream = service
            .subscribe(Topic::Stream, &alice)
            .await
            .expect("stream");
        assert_eq!(next(&mut first).await, Event::UnreadCount(0));
        assert_eq!(next(&mut second).await, Event::UnreadCount(0));

        let mut newest = 0;
        for kind in [EventKind::InstallAdded, EventKind::InstallRemoved] {
            newest = fixture.hub.record(draft(kind)).await.expect("stored").id;
        }
        for rx in [&mut first, &mut second] {
            let mut count = next(rx).await;
            if count == Event::UnreadCount(1) {
                count = next(rx).await;
            }
            assert_eq!(count, Event::UnreadCount(2));
        }
        assert!(matches!(next(&mut stream).await, Event::Appended(_)));
        assert!(matches!(next(&mut stream).await, Event::Appended(_)));

        configure(
            &service,
            &alice,
            ConfigureCommand::MarkAllRead { up_to_id: newest },
        )
        .await
        .expect("mark all");
        assert_eq!(next(&mut first).await, Event::UnreadCount(0));
        assert_eq!(next(&mut second).await, Event::UnreadCount(0));
        assert_eq!(next(&mut stream).await, Event::ReadStateChanged);
    }

    #[tokio::test]
    async fn invalid_input_is_refused_with_bad_request() {
        let (_fixture, service) = service().await;
        let ctx = windows_user("S-1-5-21-1-1001");

        let mut settings = EventSettings::default();
        settings.system_files.ignore_paths.push(String::new());
        let err = configure(&service, &ctx, ConfigureCommand::SetSettings(settings))
            .await
            .expect_err("invalid settings");
        assert_eq!(err.code, ErrorCode::BadRequest);

        let err = configure(
            &service,
            &ctx,
            ConfigureCommand::MarkRead {
                ids: vec![1; MAX_MARK_READ_IDS + 1],
            },
        )
        .await
        .expect_err("too many ids");
        assert_eq!(err.code, ErrorCode::BadRequest);

        let mut query = EventListQuery::new(TimeRange::new(0, 1), 10);
        query.kinds = vec![EventKind::DeviceAdded; MAX_LIST_KINDS + 1];
        let err = service
            .handle(Command::Read(ReadCommand::List(query)), &ctx)
            .await
            .expect_err("too many kinds");
        assert_eq!(err.code, ErrorCode::BadRequest);

        match configure(
            &service,
            &ctx,
            ConfigureCommand::SetSettings(EventSettings::default()),
        )
        .await
        .expect("valid settings")
        {
            Response::Settings(stored) => assert_eq!(stored, EventSettings::default()),
            other => panic!("unexpected {other:?}"),
        }
    }
}
