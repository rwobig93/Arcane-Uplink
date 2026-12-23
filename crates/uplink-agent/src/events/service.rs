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
use uplink_collectors::service::LagCounter;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::events::{
    Command, ConfigureCommand, Criticality, DirectionWatch, Event, EventKind, EventSettings,
    ExcludedMode, ExclusionList, ReadCommand, Response, ThroughputDirection, Topic, WatchGuard,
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

const SUBSCRIPTION_BUFFER: usize = 64;

/// At most one subscriber-lag warning per this interval.
const LAG_WARN_INTERVAL: Duration = Duration::from_secs(60);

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

/// Refusal for a `SetSettings` that changes the excluded mode while
/// anything is excluded from System file changed.
pub const EXCLUDED_MODE_NEEDS_SET_WATCH_PATHS: &str =
    "changing what exclusions do while System file changed has exclusions can only be done \
     with SetWatchPaths, which requires an elevated administrator token";

/// Refusal for a `SetSettings` that adds, removes or changes the pattern of
/// a System file changed exclusion.
pub const SYSTEM_FILE_EXCLUSIONS_NEED_SET_WATCH_PATHS: &str =
    "System file changed exclusions can only be changed with SetWatchPaths, which requires an \
     elevated administrator token";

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
    /// `(kind, added, removed, changed)` exclusion counts for each kind whose
    /// exclusions changed, entries matched by key; `changed` counts entries
    /// that keep their key but whose pattern differs. Counts only: names,
    /// paths and patterns stay out of the log.
    pub exclusions: Vec<(EventKind, usize, usize, usize)>,
    /// `(from, to)` when [`EventSettings::excluded_mode`] changed.
    pub excluded_mode: Option<(ExcludedMode, ExcludedMode)>,
    /// Whether the stored or the requested settings exclude anything from
    /// [`EventKind::SystemFileChanged`], so that switching the mode could
    /// silence system file changes. Context for the gate, not a change.
    pub system_file_exclusions: bool,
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
                    .filter(|entry| !other.contains(&entry.key))
                    .count()
            };
            let (added, removed) = (missing_from(to, from), missing_from(from, to));
            let changed = to
                .iter()
                .filter(|entry| {
                    from.find(&entry.key)
                        .is_some_and(|before| before.pattern != entry.pattern)
                })
                .count();
            if added > 0 || removed > 0 || changed > 0 {
                change
                    .exclusions
                    .push((kind.clone(), added, removed, changed));
            }
        }
        if current.excluded_mode != requested.excluded_mode {
            change.excluded_mode = Some((current.excluded_mode, requested.excluded_mode));
        }
        change.system_file_exclusions = [current, requested].iter().any(|settings| {
            !settings
                .exclusions_for(&EventKind::SystemFileChanged)
                .is_empty()
        });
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
        for (kind, added, removed, changed) in &self.exclusions {
            parts.push(format!(
                "exclusions {} +{added} -{removed} ~{changed}",
                kind.id()
            ));
        }
        if let Some((from, to)) = self.excluded_mode {
            parts.push(format!("excluded mode {}->{}", from.id(), to.id()));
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
    /// Appended events that stream subscribers missed by falling behind.
    stream_lag: Arc<LagCounter>,
}

impl EventsService {
    pub fn new(hub: Arc<EventsHub>) -> Self {
        Self {
            hub,
            settings_lock: tokio::sync::Mutex::new(()),
            stream_lag: Arc::new(LagCounter::new("events stream", LAG_WARN_INTERVAL)),
        }
    }

    /// Appended events stream subscribers missed by falling behind, ever.
    pub fn stream_lagged_total(&self) -> u64 {
        self.stream_lag.missed_total()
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
        } else if ConsentPolicy::switches_system_file_exclusions(change) {
            Err(Self::bad_request(
                EXCLUDED_MODE_NEEDS_SET_WATCH_PATHS.into(),
            ))
        } else if ConsentPolicy::changes_system_file_exclusions(change) {
            Err(Self::bad_request(
                SYSTEM_FILE_EXCLUSIONS_NEED_SET_WATCH_PATHS.into(),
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
    /// A subscriber that lags is sent `ReadStateChanged`, which makes the app
    /// reload what it shows and so recover the events it missed.
    fn stream(hub: &EventsHub, user: UserKey, lag: Arc<LagCounter>) -> mpsc::Receiver<Event> {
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
                            lag.record(skipped);
                            Event::ReadStateChanged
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
            Topic::Stream => Self::stream(&self.hub, user, self.stream_lag.clone()),
            Topic::UnreadCount => Self::unread_count(self.hub.clone(), user),
        })
    }
}

#[cfg(test)]
mod tests;
