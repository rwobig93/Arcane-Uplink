//! Held removals: an updater that uninstalls before it reinstalls shows up as
//! an `Uninstalled` in one scan and an `Installed` in a later one.
//! [`PendingRemovals`] keeps such removals back for a while; a later install
//! of the same product claims the removal and becomes one `Updated`, and a
//! removal nobody claims is released with its original timestamp once the
//! hold expires. [`RemovalHold`] persists the held set through an
//! [`InstallsPersistence`] cursor so a restart inside the window neither
//! loses nor repeats a removal.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use uplink_proto::installs::{InstallEvent, InstallEventKind, PackageRecord, PackageSourceKind};
use uplink_proto::query::UnixMs;

use super::identity::PackageIdentity;
use super::persist::InstallsPersistence;

/// How long a removal waits for a matching install.
pub const REMOVAL_HOLD: Duration = Duration::from_secs(90);

/// One held removal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRemoval {
    pub event: InstallEvent,
    pub identity: Option<String>,
    pub first_seen_ms: UnixMs,
}

/// The held removals of one backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRemovals {
    hold_ms: i64,
    items: Vec<PendingRemoval>,
}

impl Default for PendingRemovals {
    fn default() -> Self {
        Self::new(REMOVAL_HOLD)
    }
}

impl PendingRemovals {
    pub fn new(hold: Duration) -> Self {
        Self {
            hold_ms: i64::try_from(hold.as_millis()).unwrap_or(i64::MAX),
            items: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Holds a removal first seen at `now_ms`.
    pub fn hold(&mut self, event: InstallEvent, now_ms: UnixMs) {
        let identity = PackageIdentity::of(&event.package);
        self.items.push(PendingRemoval {
            event,
            identity,
            first_seen_ms: now_ms,
        });
    }

    /// Takes the held removal of the same product as `installed`: the same
    /// key first, else the same identity.
    pub fn claim(&mut self, installed: &PackageRecord) -> Option<PendingRemoval> {
        let identity = PackageIdentity::of(installed);
        let position = self
            .items
            .iter()
            .position(|held| held.event.package.key == installed.key)
            .or_else(|| {
                let identity = identity.as_ref()?;
                self.items
                    .iter()
                    .position(|held| held.identity.as_ref() == Some(identity))
            })?;
        Some(self.items.remove(position))
    }

    /// Releases every removal held for at least the hold, oldest first,
    /// with its original timestamp and precision. One first seen further ahead
    /// than the hold was held while the clock was ahead and goes out too.
    pub fn expire(&mut self, now_ms: UnixMs) -> Vec<InstallEvent> {
        let hold_ms = self.hold_ms.unsigned_abs();
        let (mut due, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.items)
            .into_iter()
            .partition(|held| now_ms.abs_diff(held.first_seen_ms) >= hold_ms);
        self.items = kept;
        due.sort_by_key(|held| held.first_seen_ms);
        due.into_iter().map(|held| held.event).collect()
    }

    /// Milliseconds until the oldest held removal is due, at most the hold.
    pub fn next_due_in(&self, now_ms: UnixMs) -> Option<UnixMs> {
        self.items
            .iter()
            .map(|held| {
                let due_ms = held.first_seen_ms.saturating_add(self.hold_ms);
                due_ms.saturating_sub(now_ms).clamp(0, self.hold_ms)
            })
            .min()
    }

    /// Runs one batch of new events through the hold:
    ///
    /// - an `Uninstalled` accepted by `holdable` is held instead of returned;
    /// - an `Installed` that claims a held removal becomes
    ///   `Updated { from_version }`, or disappears when the version did not
    ///   change (an entry deleted and re-created as is);
    /// - everything else passes through;
    /// - removals due at `now_ms` are appended.
    pub fn process(
        &mut self,
        events: Vec<InstallEvent>,
        now_ms: UnixMs,
        holdable: impl Fn(&InstallEvent) -> bool,
    ) -> Vec<InstallEvent> {
        let mut out = Vec::with_capacity(events.len());
        for event in events {
            match event.kind {
                InstallEventKind::Uninstalled if holdable(&event) => self.hold(event, now_ms),
                InstallEventKind::Installed => match self.claim(&event.package) {
                    Some(removed) if removed.event.package.version == event.package.version => {}
                    Some(removed) => out.push(InstallEvent {
                        kind: InstallEventKind::Updated {
                            from_version: removed.event.package.version,
                        },
                        ..event
                    }),
                    None => out.push(event),
                },
                _ => out.push(event),
            }
        }
        out.extend(self.expire(now_ms));
        out
    }

    /// JSON array of the held removals.
    pub fn serialize(&self) -> String {
        serde_json::to_string(&self.items).unwrap_or_else(|_| "[]".into())
    }

    /// Inverse of [`Self::serialize`]; unreadable text holds nothing.
    pub fn deserialize(text: &str, hold: Duration) -> Self {
        let mut removals = Self::new(hold);
        removals.items = serde_json::from_str(text).unwrap_or_default();
        removals
    }
}

/// [`PendingRemovals`] loaded from and saved to one persistence cursor.
pub struct RemovalHold {
    cursor: PackageSourceKind,
    hold: Duration,
    holdable: fn(&InstallEvent) -> bool,
    state: tokio::sync::Mutex<Option<PendingRemovals>>,
}

impl RemovalHold {
    /// `cursor` names the persistence cursor (e.g.
    /// `PackageSourceKind::Other("pending-removals")`); `holdable` picks the
    /// removals worth holding.
    pub fn new(
        cursor: PackageSourceKind,
        hold: Duration,
        holdable: fn(&InstallEvent) -> bool,
    ) -> Self {
        Self {
            cursor,
            hold,
            holdable,
            state: tokio::sync::Mutex::new(None),
        }
    }

    /// Runs `events` through [`PendingRemovals::process`] and saves the held
    /// set when it changed.
    pub async fn apply(
        &self,
        store: &dyn InstallsPersistence,
        events: Vec<InstallEvent>,
        now_ms: UnixMs,
    ) -> Vec<InstallEvent> {
        let mut state = self.state.lock().await;
        let pending = self.loaded(&mut state, store).await;
        let before = pending.clone();
        let events = pending.process(events, now_ms, self.holdable);
        if *pending != before {
            let _ = store.save_cursor(&self.cursor, pending.serialize()).await;
        }
        events
    }

    /// Releases the removals due at `now_ms`.
    pub async fn release_due(
        &self,
        store: &dyn InstallsPersistence,
        now_ms: UnixMs,
    ) -> Vec<InstallEvent> {
        self.apply(store, Vec::new(), now_ms).await
    }

    /// Milliseconds until the next held removal is due, once the held set is
    /// loaded.
    pub async fn next_due_in(&self, now_ms: UnixMs) -> Option<UnixMs> {
        self.state.lock().await.as_ref()?.next_due_in(now_ms)
    }

    async fn loaded<'a>(
        &self,
        state: &'a mut Option<PendingRemovals>,
        store: &dyn InstallsPersistence,
    ) -> &'a mut PendingRemovals {
        if state.is_none() {
            let text = store
                .load_cursor(&self.cursor)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            *state = Some(PendingRemovals::deserialize(&text, self.hold));
        }
        // `state` was filled above, so the default is never built.
        state.get_or_insert_with(|| PendingRemovals::deserialize("", self.hold))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installs::common::memory::MemoryPersistence;
    use uplink_proto::installs::{PackageKey, TimestampPrecision};

    const T0: UnixMs = 1_700_000_000_000;

    fn record(key: &str, name: &str, version: &str) -> PackageRecord {
        let mut record = PackageRecord::new(
            PackageKey(key.into()),
            name,
            PackageSourceKind::WindowsRegistry,
        );
        record.version = Some(version.into());
        record.extra.insert("registry_root".into(), "hklm".into());
        record.extra.insert("registry_key".into(), name.into());
        record
    }

    fn event(package: PackageRecord, kind: InstallEventKind, ts: UnixMs) -> InstallEvent {
        InstallEvent {
            package,
            kind,
            ts_unix_ms: ts,
            precision: TimestampPrecision::Detected,
            detected_by: PackageSourceKind::WindowsRegistry,
        }
    }

    fn any(_: &InstallEvent) -> bool {
        true
    }

    #[test]
    fn a_removal_held_before_the_clock_went_back_is_still_released() {
        let mut pending = PendingRemovals::default();
        let ahead = T0 + 86_400_000;
        let package = record("np:app 1|", "App", "1.0");
        let removed = event(package, InstallEventKind::Uninstalled, ahead);
        pending.hold(removed.clone(), ahead);
        assert_eq!(pending.next_due_in(T0), Some(pending.hold_ms));
        assert_eq!(pending.expire(T0), vec![removed]);
    }

    #[test]
    fn a_held_removal_claimed_by_identity_becomes_an_update() {
        let mut pending = PendingRemovals::default();
        let removed = event(
            record("np:app 1|", "App", "1.0"),
            InstallEventKind::Uninstalled,
            T0,
        );
        assert!(pending.process(vec![removed], T0, any).is_empty());
        assert_eq!(pending.len(), 1);

        let installed = event(
            record("np:app 2|", "App", "2.0"),
            InstallEventKind::Installed,
            T0 + 20_000,
        );
        let out = pending.process(vec![installed], T0 + 20_000, any);
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].kind,
            InstallEventKind::Updated {
                from_version: Some("1.0".into())
            }
        );
        assert_eq!(out[0].ts_unix_ms, T0 + 20_000);
        assert!(pending.is_empty());
    }

    #[test]
    fn the_same_version_coming_back_emits_nothing() {
        let mut pending = PendingRemovals::default();
        let app = record("np:app|", "App", "1.0");
        pending.process(
            vec![event(app.clone(), InstallEventKind::Uninstalled, T0)],
            T0,
            any,
        );
        let out = pending.process(
            vec![event(app, InstallEventKind::Installed, T0 + 5_000)],
            T0 + 5_000,
            any,
        );
        assert!(out.is_empty());
        assert!(pending.is_empty());
    }

    #[test]
    fn expiry_releases_the_removal_with_its_original_timestamp() {
        let mut pending = PendingRemovals::default();
        let removed = event(
            record("np:app|", "App", "1.0"),
            InstallEventKind::Uninstalled,
            T0 - 500,
        );
        pending.process(vec![removed.clone()], T0, any);
        assert_eq!(pending.next_due_in(T0), Some(90_000));
        assert!(pending.expire(T0 + 89_999).is_empty());
        assert_eq!(pending.expire(T0 + 90_000), vec![removed]);
        assert!(pending.next_due_in(T0).is_none());
    }

    #[test]
    fn an_unrelated_install_does_not_claim() {
        let mut pending = PendingRemovals::default();
        pending.process(
            vec![event(
                record("np:a|", "A", "1"),
                InstallEventKind::Uninstalled,
                T0,
            )],
            T0,
            any,
        );
        let other = event(record("np:b|", "B", "1"), InstallEventKind::Installed, T0);
        assert_eq!(pending.process(vec![other.clone()], T0, any), vec![other]);
        assert_eq!(pending.len(), 1);
    }

    #[test]
    fn removals_that_are_not_holdable_pass_straight_through() {
        let mut pending = PendingRemovals::default();
        let removed = event(record("np:a|", "A", "1"), InstallEventKind::Uninstalled, T0);
        let out = pending.process(vec![removed.clone()], T0, |_| false);
        assert_eq!(out, vec![removed]);
        assert!(pending.is_empty());
    }

    #[test]
    fn serialisation_round_trips_and_tolerates_garbage() {
        let mut pending = PendingRemovals::default();
        pending.hold(
            event(record("np:a|", "A", "1"), InstallEventKind::Uninstalled, T0),
            T0,
        );
        let text = pending.serialize();
        assert_eq!(PendingRemovals::deserialize(&text, REMOVAL_HOLD), pending);
        assert!(PendingRemovals::deserialize("not json", REMOVAL_HOLD).is_empty());
        assert!(PendingRemovals::deserialize("", REMOVAL_HOLD).is_empty());
    }

    #[tokio::test]
    async fn the_hold_survives_a_restart_through_the_cursor() {
        let store = MemoryPersistence::default();
        let cursor = PackageSourceKind::Other("pending-removals".into());
        let removed = event(
            record("np:app 1|", "App", "1.0"),
            InstallEventKind::Uninstalled,
            T0,
        );

        let before = RemovalHold::new(cursor.clone(), REMOVAL_HOLD, any);
        assert!(before.apply(&store, vec![removed], T0).await.is_empty());
        assert_eq!(before.next_due_in(T0).await, Some(90_000));

        let after = RemovalHold::new(cursor, REMOVAL_HOLD, any);
        let installed = event(
            record("np:app 2|", "App", "2.0"),
            InstallEventKind::Installed,
            T0 + 10_000,
        );
        let out = after.apply(&store, vec![installed], T0 + 10_000).await;
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0].kind, InstallEventKind::Updated { .. }));
        assert!(after.release_due(&store, T0 + 200_000).await.is_empty());
    }
}
