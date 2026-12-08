//! [`EventsService`]: the `events` pillar over IPC.
//!
//! Every request and subscription is bound to the caller's [`UserKey`],
//! derived from the connection's peer credentials. `Topic::UnreadCount`
//! subscriptions each recompute their own user's count when the hub's
//! generation changes and send only real changes, so marking read for one
//! user sends nothing to another.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;
use tokio::time::Instant;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::events::{
    Command, ConfigureCommand, Criticality, DirectionWatch, Event, EventKind, EventSettings,
    ExclusionList, ReadCommand, Response, ThroughputDirection, Topic, WatchGuard,
    MAX_MARK_READ_IDS, PILLAR,
};

use super::hub::EventsHub;
use super::UserKey;
use crate::authz::{AuthzDecision, ConsentGate, ConsentPolicy};
use crate::dispatch::{PillarService, RequestContext};

/// Upper bound on kinds in one list filter.
pub const MAX_LIST_KINDS: usize = 64;

/// Unread count updates are sent at most this often per subscription.
pub const UNREAD_COUNT_MIN_INTERVAL: Duration = Duration::from_millis(250);

const SUBSCRIPTION_BUFFER: usize = 16;

/// Refusal for a `SetSettings` whose `system_files` differ from the stored
/// ones.
pub const PATHS_NEED_SET_WATCH_PATHS: &str =
    "system_files can only be changed with SetWatchPaths, which requires an elevated \
     administrator token";

/// Refusal for a `SetSettings` that turns System file changed off or lowers
/// its criticality.
pub const SILENCING_SYSTEM_FILES_NEEDS_SET_WATCH_PATHS: &str =
    "turning off System file changed or lowering its criticality can only be done with \
     SetWatchPaths, which requires an elevated administrator token";

/// What a `SetSettings` or `SetWatchPaths` request changes relative to the
/// stored settings.
/// Drives both the consent class ([`ConsentPolicy::event_change_class`]) and
/// the audit line, so the log records exactly what the gate judged, including
/// kinds an unelevated caller turned off or lowered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsChange {
    /// New entry count when `system_files.extra_paths` changed.
    pub extra_paths: Option<usize>,
    /// New entry count when `system_files.ignore_paths` changed.
    pub ignore_paths: Option<usize>,
    pub disabled: Vec<EventKind>,
    pub enabled: Vec<EventKind>,
    /// `(kind, from, to)` with `to < from`.
    pub lowered: Vec<(EventKind, Criticality, Criticality)>,
    /// `(kind, from, to)` with `to > from`.
    pub raised: Vec<(EventKind, Criticality, Criticality)>,
    /// `(direction, from, to)` for each throughput direction whose switch or
    /// threshold changed.
    pub throughput: Vec<(ThroughputDirection, DirectionWatch, DirectionWatch)>,
    /// `(kind, ignore)` for each first-seen kind whose ignore-system-processes
    /// option changed.
    pub ignore_system: Vec<(EventKind, bool)>,
    /// `(kind, added, removed)` app exclusion counts for each kind whose
    /// exclusions changed. Counts only: app names and paths stay out of the
    /// log.
    pub exclusions: Vec<(EventKind, usize, usize)>,
}

impl SettingsChange {
    /// Kinds are compared by their effective setting, so a kind missing from
    /// either map counts as its default.
    pub fn between(current: &EventSettings, requested: &EventSettings) -> Self {
        let mut change = Self::default();
        let paths = |from: &Vec<String>, to: &Vec<String>| (from != to).then_some(to.len());
        change.extra_paths = paths(
            &current.system_files.extra_paths,
            &requested.system_files.extra_paths,
        );
        change.ignore_paths = paths(
            &current.system_files.ignore_paths,
            &requested.system_files.ignore_paths,
        );
        let kinds: BTreeSet<&EventKind> =
            current.kinds.keys().chain(requested.kinds.keys()).collect();
        for kind in kinds {
            let (from, to) = (current.effective(kind), requested.effective(kind));
            match (from.enabled, to.enabled) {
                (true, false) => change.disabled.push(kind.clone()),
                (false, true) => change.enabled.push(kind.clone()),
                _ => {}
            }
            if to.criticality < from.criticality {
                change
                    .lowered
                    .push((kind.clone(), from.criticality, to.criticality));
            } else if to.criticality > from.criticality {
                change
                    .raised
                    .push((kind.clone(), from.criticality, to.criticality));
            }
        }
        for direction in [
            ThroughputDirection::Combined,
            ThroughputDirection::Inbound,
            ThroughputDirection::Outbound,
        ] {
            let from = *current.network_throughput.direction(direction);
            let to = *requested.network_throughput.direction(direction);
            if from != to {
                change.throughput.push((direction, from, to));
            }
        }
        for kind in [
            EventKind::NetworkFirstSeen,
            EventKind::NetworkServiceFirstSeen,
        ] {
            let to = requested.network_first_seen.ignores_system(&kind);
            if current.network_first_seen.ignores_system(&kind) != to {
                change.ignore_system.push((kind, to));
            }
        }
        let kinds: BTreeSet<&EventKind> = current
            .exclusions
            .keys()
            .chain(requested.exclusions.keys())
            .collect();
        for kind in kinds {
            let (from, to) = (current.exclusions_for(kind), requested.exclusions_for(kind));
            let missing_from = |list: &ExclusionList, other: &ExclusionList| {
                list.iter()
                    .filter(|entry| !other.contains(&entry.app_identity_id))
                    .count()
            };
            let (added, removed) = (missing_from(to, from), missing_from(from, to));
            if added > 0 || removed > 0 {
                change.exclusions.push((kind.clone(), added, removed));
            }
        }
        change
    }
}

/// One line for the agent log: section names, kind ids and counts, never
/// path values or app names.
impl fmt::Display for SettingsChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if let Some(count) = self.extra_paths {
            parts.push(format!("extra_paths changed ({count} entries)"));
        }
        if let Some(count) = self.ignore_paths {
            parts.push(format!("ignore_paths changed ({count} entries)"));
        }
        let ids = |kinds: &[EventKind]| {
            kinds
                .iter()
                .map(|kind| kind.id().into_owned())
                .collect::<Vec<_>>()
                .join(",")
        };
        if !self.disabled.is_empty() {
            parts.push(format!("disabled [{}]", ids(&self.disabled)));
        }
        if !self.enabled.is_empty() {
            parts.push(format!("enabled [{}]", ids(&self.enabled)));
        }
        let levels = |moves: &[(EventKind, Criticality, Criticality)]| {
            moves
                .iter()
                .map(|(kind, from, to)| format!("{} {from:?}->{to:?}", kind.id()))
                .collect::<Vec<_>>()
                .join(",")
        };
        if !self.lowered.is_empty() {
            parts.push(format!("criticality lowered [{}]", levels(&self.lowered)));
        }
        if !self.raised.is_empty() {
            parts.push(format!("criticality raised [{}]", levels(&self.raised)));
        }
        for (direction, from, to) in &self.throughput {
            let name = match direction {
                ThroughputDirection::Combined => "combined",
                ThroughputDirection::Inbound => "inbound",
                ThroughputDirection::Outbound => "outbound",
            };
            if from.enabled != to.enabled {
                let state = if to.enabled { "enabled" } else { "disabled" };
                parts.push(format!("{name} throughput {state}"));
            }
            if from.threshold_mbps != to.threshold_mbps {
                parts.push(format!(
                    "{name} throughput threshold {}->{} Mbps",
                    from.threshold_mbps, to.threshold_mbps
                ));
            }
        }
        for (kind, ignore) in &self.ignore_system {
            let state = if *ignore { "on" } else { "off" };
            parts.push(format!("{} ignore system processes {state}", kind.id()));
        }
        for (kind, added, removed) in &self.exclusions {
            parts.push(format!("exclusions {} +{added} -{removed}", kind.id()));
        }
        if parts.is_empty() {
            f.write_str("no changes")
        } else {
            f.write_str(&parts.join("; "))
        }
    }
}

pub struct EventsService {
    hub: Arc<EventsHub>,
    /// Held from reading the stored settings to storing the new ones, so a
    /// request is classified against the settings it actually replaces.
    settings_lock: tokio::sync::Mutex<()>,
}

impl EventsService {
    pub fn new(hub: Arc<EventsHub>) -> Self {
        Self {
            hub,
            settings_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn bad_request(message: String) -> RemoteError {
        RemoteError::new(ErrorCode::BadRequest, message)
    }

    fn check_mark_ids(ids: &[i64]) -> Result<(), RemoteError> {
        if ids.len() > MAX_MARK_READ_IDS {
            return Err(Self::bad_request(format!(
                "at most {MAX_MARK_READ_IDS} ids may be marked at once, got {}",
                ids.len()
            )));
        }
        Ok(())
    }

    fn refuse(decision: AuthzDecision) -> Result<(), RemoteError> {
        match decision {
            AuthzDecision::Allow => Ok(()),
            AuthzDecision::Deny { reason } => {
                Err(RemoteError::new(ErrorCode::PermissionDenied, reason))
            }
        }
    }

    /// `SetSettings` may not carry what only `SetWatchPaths` may change,
    /// whoever sends it: on Linux the dispatcher has already chosen the
    /// polkit action from the command alone.
    fn reserved_for_watch_paths(change: &SettingsChange) -> Result<(), RemoteError> {
        if ConsentPolicy::changes_watch_paths(change) {
            Err(Self::bad_request(PATHS_NEED_SET_WATCH_PATHS.into()))
        } else if ConsentPolicy::silences_system_files(change) {
            Err(Self::bad_request(
                SILENCING_SYSTEM_FILES_NEEDS_SET_WATCH_PATHS.into(),
            ))
        } else {
            Ok(())
        }
    }

    /// Validates, refuses what only `SetWatchPaths` may change, classifies
    /// against the stored settings, enforces consent, stores, and writes one
    /// audit line naming the caller and what changed.
    async fn set_settings(
        &self,
        settings: EventSettings,
        user: &UserKey,
        ctx: &RequestContext,
    ) -> Result<Response, RemoteError> {
        settings
            .validate()
            .map_err(|err| Self::bad_request(err.to_string()))?;
        let _guard = self.settings_lock.lock().await;
        let change = SettingsChange::between(&self.hub.settings(), &settings);
        if let Err(err) = Self::reserved_for_watch_paths(&change) {
            tracing::warn!(%user, %change, "event settings change refused: needs SetWatchPaths");
            return Err(err);
        }
        let class = ConsentPolicy::event_change_class(&change);
        if let Err(err) = Self::refuse(ConsentGate::check_event_change(&ctx.peer, &change)) {
            tracing::warn!(%user, ?class, %change, "event settings change refused");
            return Err(err);
        }
        let stored = self.hub.set_settings(settings).await?;
        tracing::info!(%user, ?class, %change, "event settings changed over ipc");
        Ok(Response::Settings(stored))
    }

    /// Applies `guard` to the stored settings, validates the result,
    /// enforces the `Privileged` class, stores, and writes the same audit
    /// line as [`Self::set_settings`].
    async fn set_watch_paths(
        &self,
        guard: WatchGuard,
        user: &UserKey,
        ctx: &RequestContext,
    ) -> Result<Response, RemoteError> {
        let _lock = self.settings_lock.lock().await;
        let current = self.hub.settings();
        let settings = guard.applied_to(&current);
        settings
            .validate()
            .map_err(|err| Self::bad_request(err.to_string()))?;
        let change = SettingsChange::between(&current, &settings);
        let class = ConsentPolicy::class_for(PILLAR, "SetWatchPaths");
        if let Err(err) = Self::refuse(ConsentGate::check_watch_paths(&ctx.peer, &change)) {
            tracing::warn!(%user, ?class, %change, "event settings change refused");
            return Err(err);
        }
        let stored = self.hub.set_settings(settings).await?;
        tracing::info!(%user, ?class, %change, "event settings changed over ipc");
        Ok(Response::Settings(stored))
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
                match hub.unread_count(&user).await {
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
        // Second, narrower gate than the tier check, as in the other pillars.
        // The settings commands are checked inside their handlers instead,
        // against the stored settings they replace.
        if let Command::Configure(configure) = &command {
            if !matches!(
                configure,
                ConfigureCommand::SetSettings(_) | ConfigureCommand::SetWatchPaths(_)
            ) {
                Self::refuse(ConsentGate::check_command(&ctx.peer, configure))?;
            }
        }
        match command {
            Command::Read(ReadCommand::List(query)) => {
                if query.kinds.len() > MAX_LIST_KINDS {
                    return Err(Self::bad_request(format!(
                        "at most {MAX_LIST_KINDS} kinds may be listed, got {}",
                        query.kinds.len()
                    )));
                }
                Ok(Response::Events(self.hub.list(&user, &query).await?))
            }
            Command::Read(ReadCommand::UnreadCount) => {
                Ok(Response::UnreadCount(self.hub.unread_count(&user).await?))
            }
            Command::Read(ReadCommand::Settings) => Ok(Response::Settings(self.hub.settings())),
            Command::Configure(ConfigureCommand::MarkRead { ids }) => {
                Self::check_mark_ids(&ids)?;
                self.hub.mark_read(&user, ids).await?;
                Ok(Response::Ack)
            }
            Command::Configure(ConfigureCommand::MarkUnread { ids }) => {
                Self::check_mark_ids(&ids)?;
                self.hub.mark_unread(&user, ids).await?;
                Ok(Response::Ack)
            }
            Command::Configure(ConfigureCommand::MarkAllRead { up_to_id }) => {
                self.hub.mark_all_read(&user, up_to_id).await?;
                Ok(Response::Ack)
            }
            Command::Configure(ConfigureCommand::SetSettings(settings)) => {
                self.set_settings(settings, &user, ctx).await
            }
            Command::Configure(ConfigureCommand::SetWatchPaths(guard)) => {
                self.set_watch_paths(guard, &user, ctx).await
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
    use uplink_proto::events::{EventListQuery, KindSetting};
    use uplink_proto::query::TimeRange;
    use uplink_proto::transport::{PeerCredentials, UnixPeer, WindowsPeer};

    use super::super::hub::test_support::{draft, Fixture};
    use super::super::sink::EventDraft;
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
    async fn mark_unread_publishes_the_new_count_to_that_users_sessions() {
        let (fixture, service) = service().await;
        let (alice, bob) = (unix_user(1000), unix_user(1001));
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
        let mut bob_count = service
            .subscribe(Topic::UnreadCount, &bob)
            .await
            .expect("bob");
        for rx in [&mut first, &mut second, &mut bob_count] {
            assert_eq!(next(rx).await, Event::UnreadCount(0));
        }

        let record = fixture
            .hub
            .record(draft(EventKind::InstallAdded))
            .await
            .expect("stored");
        for rx in [&mut first, &mut second, &mut bob_count] {
            assert_eq!(next(rx).await, Event::UnreadCount(1));
        }
        assert_eq!(next(&mut stream).await, Event::Appended(record.clone()));
        configure(
            &service,
            &alice,
            ConfigureCommand::MarkAllRead {
                up_to_id: record.id,
            },
        )
        .await
        .expect("mark all");
        assert_eq!(next(&mut first).await, Event::UnreadCount(0));
        assert_eq!(next(&mut second).await, Event::UnreadCount(0));
        assert_eq!(next(&mut stream).await, Event::ReadStateChanged);

        let reply = configure(
            &service,
            &alice,
            ConfigureCommand::MarkUnread {
                ids: vec![record.id],
            },
        )
        .await
        .expect("mark unread");
        assert_eq!(reply, Response::Ack);
        assert_eq!(next(&mut first).await, Event::UnreadCount(1));
        assert_eq!(next(&mut second).await, Event::UnreadCount(1));
        assert_eq!(next(&mut stream).await, Event::ReadStateChanged);
        assert_quiet(&mut bob_count).await;
        assert_eq!(unread(&service, &alice).await, 1);
        assert_eq!(unread(&service, &bob).await, 1);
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
        let err = configure(
            &service,
            &ctx,
            ConfigureCommand::MarkUnread {
                ids: vec![1; MAX_MARK_READ_IDS + 1],
            },
        )
        .await
        .expect_err("too many ids to mark unread");
        assert_eq!(err.code, ErrorCode::BadRequest);
        configure(
            &service,
            &ctx,
            ConfigureCommand::MarkUnread {
                ids: vec![1; MAX_MARK_READ_IDS],
            },
        )
        .await
        .expect("at the cap");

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

    fn windows_peer(sid: &str, elevated: bool) -> RequestContext {
        RequestContext {
            peer: PeerCredentials::Windows(WindowsPeer {
                pid: 1,
                user_sid: sid.into(),
                is_local_system: false,
                is_elevated_admin: elevated,
                is_interactive: true,
            }),
            protocol_version: 1,
        }
    }

    /// Settings with one extra path in this host's path style.
    fn with_extra_path(name: &str) -> EventSettings {
        let mut settings = EventSettings::default();
        settings.system_files.extra_paths.push(native_path(name));
        settings
    }

    fn native_path(name: &str) -> String {
        if cfg!(windows) {
            format!(r"C:\{name}")
        } else {
            format!("/{name}")
        }
    }

    /// Captures every formatted log line written while it is the default
    /// subscriber on this thread.
    #[derive(Clone, Default)]
    struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Captured {
        fn install(&self) -> tracing::subscriber::DefaultGuard {
            // With a single live dispatcher, tracing computes a new callsite's interest from the
            // registering thread's own default, so a parallel test without a subscriber caches
            // this callsite as disabled. A second permanent dispatcher forces it to consult
            // every dispatcher instead.
            static ANCHOR: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
            ANCHOR.get_or_init(|| {
                tracing::Dispatch::new(
                    tracing_subscriber::fmt()
                        .with_writer(std::io::sink)
                        .with_max_level(tracing::Level::INFO)
                        .finish(),
                )
            });
            let writer = self.clone();
            let guard = tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_writer(move || writer.clone())
                    .with_ansi(false)
                    .with_max_level(tracing::Level::INFO)
                    .finish(),
            );
            // Another test may have cached this callsite as disabled while no subscriber was set.
            tracing::callsite::rebuild_interest_cache();
            guard
        }

        fn lines(&self) -> Vec<String> {
            String::from_utf8_lossy(&self.0.lock().unwrap())
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    fn system_files(setting: KindSetting) -> EventSettings {
        let mut settings = EventSettings::default();
        settings.kinds.insert(EventKind::SystemFileChanged, setting);
        settings
    }

    /// The silencing moves away from the default `Notify`.
    const SILENCED: [KindSetting; 3] = [
        KindSetting::new(false, Criticality::Notify),
        KindSetting::new(true, Criticality::Event),
        KindSetting::new(true, Criticality::Log),
    ];

    fn watch_paths(extra: &[&str], system_file_changed: Option<KindSetting>) -> ConfigureCommand {
        ConfigureCommand::SetWatchPaths(WatchGuard {
            system_files: Some(uplink_proto::events::SystemFileWatch {
                extra_paths: extra.iter().map(|name| native_path(name)).collect(),
                ignore_paths: Vec::new(),
            }),
            system_file_changed,
        })
    }

    /// Paths and silencing System file changed travel only through
    /// `SetWatchPaths`, whoever sends `SetSettings`.
    #[tokio::test]
    async fn set_settings_refuses_paths_and_silencing_system_files_for_every_caller() {
        let (fixture, service) = service().await;
        let callers = [
            windows_peer("S-1-5-21-1-1001", false),
            windows_peer("S-1-5-21-1-1001", true),
            unix_user(1000),
        ];
        let mut ignored = EventSettings::default();
        ignored.system_files.ignore_paths.push(native_path("Data"));
        for ctx in &callers {
            for settings in [with_extra_path("Data"), ignored.clone()] {
                let err = configure(&service, ctx, ConfigureCommand::SetSettings(settings))
                    .await
                    .expect_err("paths need SetWatchPaths");
                assert_eq!(err.code, ErrorCode::BadRequest);
                assert_eq!(err.message, PATHS_NEED_SET_WATCH_PATHS);
            }
            for setting in SILENCED {
                let err = configure(
                    &service,
                    ctx,
                    ConfigureCommand::SetSettings(system_files(setting)),
                )
                .await
                .expect_err("silencing system files needs SetWatchPaths");
                assert_eq!(err.code, ErrorCode::BadRequest);
                assert!(
                    err.message.contains("System file changed")
                        && err.message.contains("SetWatchPaths"),
                    "{}",
                    err.message
                );
            }
        }
        assert_eq!(fixture.hub.settings(), EventSettings::default());

        let standard = &callers[0];
        let raised = system_files(KindSetting::new(true, Criticality::Alert));
        configure(
            &service,
            standard,
            ConfigureCommand::SetSettings(raised.clone()),
        )
        .await
        .expect("raising system files needs no elevation");
        assert_eq!(fixture.hub.settings(), raised);
        let err = configure(
            &service,
            standard,
            ConfigureCommand::SetSettings(EventSettings::default()),
        )
        .await
        .expect_err("lowering system files back to the default needs SetWatchPaths");
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(fixture.hub.settings(), raised);

        let mut off = system_files(KindSetting::new(false, Criticality::Notify));
        configure(
            &service,
            &callers[1],
            ConfigureCommand::SetWatchPaths(WatchGuard {
                system_files: None,
                system_file_changed: off.kinds.get(&EventKind::SystemFileChanged).copied(),
            }),
        )
        .await
        .expect("elevated");
        assert_eq!(fixture.hub.settings(), off);
        off.kinds.insert(
            EventKind::SystemFileChanged,
            KindSetting::new(true, Criticality::Notify),
        );
        configure(
            &service,
            standard,
            ConfigureCommand::SetSettings(off.clone()),
        )
        .await
        .expect("turning system files back on needs no elevation");
        assert_eq!(fixture.hub.settings(), off);
    }

    #[tokio::test]
    async fn set_watch_paths_needs_an_elevated_windows_token() {
        let (fixture, service) = service().await;
        let standard = windows_peer("S-1-5-21-1-1001", false);
        let elevated = windows_peer("S-1-5-21-1-1001", true);

        let err = configure(&service, &standard, watch_paths(&["Data"], None))
            .await
            .expect_err("paths need elevation");
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert_ne!(
            err.message,
            crate::authz::NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES
        );
        for setting in SILENCED {
            let err = configure(&service, &standard, watch_paths(&[], Some(setting)))
                .await
                .expect_err("silencing needs elevation");
            assert_eq!(err.code, ErrorCode::PermissionDenied);
            assert_eq!(
                err.message,
                crate::authz::NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES
            );
        }
        configure(&service, &standard, watch_paths(&[], None))
            .await
            .expect_err("the command itself is privileged");
        assert_eq!(fixture.hub.settings(), EventSettings::default());

        configure(&service, &elevated, watch_paths(&["Data"], None))
            .await
            .expect("an elevated administrator may add a path");
        assert_eq!(fixture.hub.settings(), with_extra_path("Data"));
        let silenced = KindSetting::new(true, Criticality::Log);
        configure(
            &service,
            &elevated,
            ConfigureCommand::SetWatchPaths(WatchGuard {
                system_files: None,
                system_file_changed: Some(silenced),
            }),
        )
        .await
        .expect("an elevated administrator may lower system files");
        let stored = fixture.hub.settings();
        assert_eq!(stored.system_files, with_extra_path("Data").system_files);
        assert_eq!(stored.effective(&EventKind::SystemFileChanged), silenced);
    }

    /// The settings an older UI sends back carry the stored paths and the
    /// stored System file changed setting unchanged, so it keeps working.
    #[tokio::test]
    async fn set_settings_with_the_stored_paths_and_system_files_is_accepted() {
        let (fixture, service) = service().await;
        let lowered = KindSetting::new(true, Criticality::Event);
        configure(
            &service,
            &windows_peer("S-1-5-21-1-1001", true),
            watch_paths(&["Data"], Some(lowered)),
        )
        .await
        .expect("elevated");
        let mut resent = fixture.hub.settings();
        resent.kinds.insert(
            EventKind::InstallAdded,
            KindSetting::new(false, Criticality::Notify),
        );
        resent.network_throughput.inbound.threshold_mbps = 250;
        for ctx in [windows_peer("S-1-5-21-1-1002", false), unix_user(1000)] {
            configure(
                &service,
                &ctx,
                ConfigureCommand::SetSettings(resent.clone()),
            )
            .await
            .expect("nothing reserved for SetWatchPaths changed");
            assert_eq!(fixture.hub.settings(), resent);
        }
    }

    #[tokio::test]
    async fn remote_device_and_pseudo_paths_are_bad_requests_even_when_elevated() {
        let (fixture, service) = service().await;
        let elevated = windows_peer("S-1-5-21-1-1001", true);
        let refused: &[&str] = if cfg!(windows) {
            &[r"\\attacker@80\x", r"\\?\UNC\host\share", r"\\.\pipe\x"]
        } else {
            &["/proc/1/environ", "/dev/sda", "/etc/../sys"]
        };
        for path in refused {
            let system_files = uplink_proto::events::SystemFileWatch {
                extra_paths: vec![(*path).into()],
                ignore_paths: Vec::new(),
            };
            let settings = EventSettings {
                system_files: system_files.clone(),
                ..EventSettings::default()
            };
            let guard = WatchGuard {
                system_files: Some(system_files),
                system_file_changed: None,
            };
            for command in [
                ConfigureCommand::SetSettings(settings),
                ConfigureCommand::SetWatchPaths(guard),
            ] {
                let err = configure(&service, &elevated, command)
                    .await
                    .expect_err("refused path");
                assert_eq!(err.code, ErrorCode::BadRequest, "{path}");
            }
        }
        assert_eq!(fixture.hub.settings(), EventSettings::default());
    }

    #[tokio::test]
    async fn an_unelevated_windows_user_may_make_the_log_louder() {
        let (fixture, service) = service().await;
        let standard = windows_peer("S-1-5-21-1-1001", false);
        let mut louder = EventSettings::default();
        louder.kinds.insert(
            EventKind::InstallAdded,
            KindSetting::new(true, Criticality::Alert),
        );
        louder.kinds.insert(
            EventKind::DeviceAdded,
            KindSetting::new(true, Criticality::Notify),
        );
        louder.network_throughput.combined.threshold_mbps = 900;
        configure(
            &service,
            &standard,
            ConfigureCommand::SetSettings(louder.clone()),
        )
        .await
        .expect("raising and the threshold need no elevation");
        assert_eq!(fixture.hub.settings(), louder);
        configure(
            &service,
            &standard,
            ConfigureCommand::MarkAllRead { up_to_id: 1 },
        )
        .await
        .expect("read state needs no elevation");
        configure(
            &service,
            &standard,
            ConfigureCommand::MarkUnread { ids: vec![1] },
        )
        .await
        .expect("unread state needs no elevation");
    }

    #[tokio::test]
    async fn an_unelevated_windows_user_may_quieten_ordinary_kinds_and_is_audited() {
        let (fixture, service) = service().await;
        let captured = Captured::default();
        let _guard = captured.install();
        let standard = windows_peer("S-1-5-21-1-1002", false);
        let mut quieter = EventSettings::default();
        quieter.kinds.insert(
            EventKind::InstallAdded,
            KindSetting::new(false, Criticality::Notify),
        );
        quieter.kinds.insert(
            EventKind::InstallUpdated,
            KindSetting::new(true, Criticality::Log),
        );
        quieter.network_throughput.combined.threshold_mbps = 900;
        configure(
            &service,
            &standard,
            ConfigureCommand::SetSettings(quieter.clone()),
        )
        .await
        .expect("turning off and lowering an ordinary kind need no elevation");
        assert_eq!(fixture.hub.settings(), quieter);

        let audit: Vec<String> = captured
            .lines()
            .into_iter()
            .filter(|line| line.contains("event settings changed over ipc"))
            .collect();
        assert_eq!(audit.len(), 1, "{audit:?}");
        let line = &audit[0];
        assert!(line.contains("win:S-1-5-21-1-1002"), "{line}");
        assert!(line.contains("LocalSetting"), "{line}");
        assert!(line.contains("disabled [install_added]"), "{line}");
        assert!(
            line.contains("criticality lowered [install_updated Notify->Log]"),
            "{line}"
        );
    }

    /// Linux applies polkit in the dispatcher (`auth_admin` for the
    /// `Privileged` `SetWatchPaths`), so a request that reaches the pillar is
    /// not asked again.
    #[tokio::test]
    async fn a_linux_caller_changes_paths_through_set_watch_paths() {
        let (fixture, service) = service().await;
        configure(&service, &unix_user(1000), watch_paths(&["data"], None))
            .await
            .expect("admitted by the dispatcher");
        assert_eq!(fixture.hub.settings(), with_extra_path("data"));
    }

    #[tokio::test]
    async fn a_burst_of_appends_collapses_into_one_recount() {
        let (fixture, service) = service().await;
        let alice = unix_user(1000);
        let mut count = service
            .subscribe(Topic::UnreadCount, &alice)
            .await
            .expect("sub");
        assert_eq!(next(&mut count).await, Event::UnreadCount(0));

        for index in 0..5 {
            fixture
                .hub
                .record(EventDraft {
                    ts_unix_ms: 1_000 + index,
                    ..draft(EventKind::InstallAdded)
                })
                .await
                .expect("stored");
        }

        let mut seen = Vec::new();
        while let Ok(Some(event)) = tokio::time::timeout(QUIET, count.recv()).await {
            seen.push(event);
        }
        assert_eq!(seen.last(), Some(&Event::UnreadCount(5)), "{seen:?}");
        assert!(seen.len() <= 2, "one recount per interval: {seen:?}");
    }

    #[tokio::test]
    async fn a_lagging_stream_subscriber_is_told_to_refresh_read_state() {
        let (fixture, service) = service().await;
        let alice = unix_user(1000);
        let mut stream = service.subscribe(Topic::Stream, &alice).await.expect("sub");
        let other = UserKey("unix:2000".into());
        for _ in 0..200 {
            fixture.hub.read_state_changed(&other);
        }
        assert_eq!(next(&mut stream).await, Event::ReadStateChanged);
    }
    #[tokio::test]
    async fn an_accepted_change_writes_one_audit_line_without_path_values() {
        let (_fixture, service) = service().await;
        let captured = Captured::default();
        let _guard = captured.install();
        let elevated = windows_peer("S-1-5-21-1-1001", true);
        configure(
            &service,
            &elevated,
            watch_paths(
                &["Secret-Folder-Name"],
                Some(KindSetting::new(false, Criticality::Log)),
            ),
        )
        .await
        .expect("stored");

        let audit: Vec<String> = captured
            .lines()
            .into_iter()
            .filter(|line| line.contains("event settings changed over ipc"))
            .collect();
        assert_eq!(audit.len(), 1, "{audit:?}");
        let line = &audit[0];
        assert!(line.contains("INFO"), "{line}");
        assert!(line.contains("win:S-1-5-21-1-1001"), "{line}");
        assert!(line.contains("Privileged"), "{line}");
        assert!(line.contains("extra_paths changed (1 entries)"), "{line}");
        assert!(line.contains("disabled [system_file_changed]"), "{line}");
        assert!(
            line.contains("criticality lowered [system_file_changed Notify->Log]"),
            "{line}"
        );
        assert!(!line.contains("Secret-Folder-Name"), "{line}");
    }

    #[test]
    fn a_settings_change_lists_sections_and_kinds() {
        let current = EventSettings::default();
        assert_eq!(
            SettingsChange::between(&current, &current).to_string(),
            "no changes"
        );
        let mut requested = current.clone();
        requested.kinds.insert(
            EventKind::DeviceRemoved,
            KindSetting::new(true, Criticality::Alert),
        );
        requested.network_throughput.combined.threshold_mbps = 750;
        requested.system_files.ignore_paths = vec!["/a".into(), "/b".into()];
        let change = SettingsChange::between(&current, &requested);
        assert_eq!(change.ignore_paths, Some(2));
        assert_eq!(change.extra_paths, None);
        assert!(change.disabled.is_empty() && change.lowered.is_empty());
        assert_eq!(
            change.to_string(),
            "ignore_paths changed (2 entries); criticality raised [device_removed Log->Alert]; \
             combined throughput threshold 1000->750 Mbps"
        );
    }

    #[test]
    fn a_throughput_change_names_the_direction_that_changed() {
        let current = EventSettings::default();
        let mut requested = current.clone();
        requested.network_throughput.inbound.threshold_mbps = 300;
        requested.network_throughput.outbound.enabled = false;
        let change = SettingsChange::between(&current, &requested);
        assert_eq!(
            change.to_string(),
            "inbound throughput threshold 500->300 Mbps; outbound throughput disabled"
        );
        assert_eq!(change.throughput.len(), 2);
        assert_eq!(change.throughput[0].0, ThroughputDirection::Inbound);
    }

    fn exclusion(id: &str) -> uplink_proto::events::AppExclusion {
        uplink_proto::events::AppExclusion::new(
            id,
            format!("Secret-App-{id}"),
            Some(format!(r"C:\Secret-Folder\{id}.exe")),
        )
    }

    #[test]
    fn an_exclusion_change_counts_entries_and_names_no_app() {
        let kind = EventKind::NetworkThroughput;
        let current = EventSettings::default()
            .with_exclusion(&kind, exclusion("app-1"))
            .with_exclusion(&kind, exclusion("app-2"));
        let requested = current
            .without_exclusion(&kind, "app-1")
            .with_exclusion(&kind, exclusion("app-3"))
            .with_exclusion(&kind, exclusion("app-4"));
        let change = SettingsChange::between(&current, &requested);
        assert_eq!(change.exclusions, [(kind.clone(), 2, 1)]);
        let line = change.to_string();
        assert_eq!(line, "exclusions network_throughput +2 -1");
        assert!(!line.contains("Secret") && !line.contains("app-"), "{line}");

        assert_eq!(
            SettingsChange::between(&current, &EventSettings::default()).to_string(),
            "exclusions network_throughput +0 -2"
        );
        assert!(SettingsChange::between(&current, &current)
            .exclusions
            .is_empty());
    }

    #[tokio::test]
    async fn an_unelevated_user_may_exclude_an_app_and_is_audited_by_count() {
        let (fixture, service) = service().await;
        let captured = Captured::default();
        let _guard = captured.install();
        let standard = windows_peer("S-1-5-21-1-1003", false);
        let excluded = EventSettings::default()
            .with_exclusion(&EventKind::NetworkThroughput, exclusion("app-1"));
        configure(
            &service,
            &standard,
            ConfigureCommand::SetSettings(excluded.clone()),
        )
        .await
        .expect("an exclusion needs no elevation");
        assert_eq!(fixture.hub.settings(), excluded);
        configure(
            &service,
            &unix_user(1000),
            ConfigureCommand::SetSettings(EventSettings::default()),
        )
        .await
        .expect("removing it needs no elevation either");
        assert_eq!(fixture.hub.settings(), EventSettings::default());

        let audit: Vec<String> = captured
            .lines()
            .into_iter()
            .filter(|line| line.contains("event settings changed over ipc"))
            .collect();
        assert_eq!(audit.len(), 2, "{audit:?}");
        assert!(audit[0].contains("LocalSetting"), "{}", audit[0]);
        assert!(
            audit[0].contains("exclusions network_throughput +1 -0"),
            "{}",
            audit[0]
        );
        assert!(
            audit[1].contains("exclusions network_throughput +0 -1"),
            "{}",
            audit[1]
        );
        assert!(
            audit.iter().all(|line| !line.contains("Secret")),
            "{audit:?}"
        );
    }

    #[tokio::test]
    async fn exclusions_for_system_file_changed_are_a_bad_request_for_every_caller() {
        let (fixture, service) = service().await;
        let mut settings = EventSettings::default();
        settings.exclusions.insert(
            EventKind::SystemFileChanged,
            [exclusion("app-1")].into_iter().collect(),
        );
        for ctx in [
            windows_peer("S-1-5-21-1-1001", false),
            windows_peer("S-1-5-21-1-1001", true),
            unix_user(1000),
        ] {
            let err = configure(
                &service,
                &ctx,
                ConfigureCommand::SetSettings(settings.clone()),
            )
            .await
            .expect_err("unsupported kind");
            assert_eq!(err.code, ErrorCode::BadRequest);
        }
        let unknown = EventSettings::default().with_exclusion(
            &EventKind::NetworkThroughput,
            uplink_proto::events::AppExclusion::new(
                uplink_core::identity::UNKNOWN_PROCESS_ID,
                "Unknown process",
                None,
            ),
        );
        let err = configure(
            &service,
            &unix_user(1000),
            ConfigureCommand::SetSettings(unknown),
        )
        .await
        .expect_err("the shared unknown process cannot be excluded");
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(fixture.hub.settings(), EventSettings::default());
    }

    #[test]
    fn an_ignore_system_change_names_the_kind() {
        let current = EventSettings::default();
        let mut requested = current.clone();
        requested.network_first_seen.ignore_system_services = false;
        let change = SettingsChange::between(&current, &requested);
        assert_eq!(
            change.ignore_system,
            [(EventKind::NetworkServiceFirstSeen, false)]
        );
        assert_eq!(
            change.to_string(),
            format!(
                "{} ignore system processes off",
                EventKind::NetworkServiceFirstSeen.id()
            )
        );
        assert_eq!(
            SettingsChange::between(&requested, &current).to_string(),
            format!(
                "{} ignore system processes on",
                EventKind::NetworkServiceFirstSeen.id()
            )
        );
    }
}
