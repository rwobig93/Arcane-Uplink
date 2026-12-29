//! Linux installs implementation: one [`PackageSource`] per
//! backend (dpkg/apt, dnf5/dnf, pacman, zypper, snap, flatpak, PackageKit,
//! AppImage, rpm-ostree), auto-detected at build time and driven by a small
//! private engine that:
//!
//! - reconciles each source (journal read, or snapshot diff via
//!   [`InventoryDiff`] for sources without a journal) on startup and after
//!   every change signal / poll tick;
//! - persists events, inventories and journal cursors through
//!   [`InstallsPersistence`] so a restart resumes without re-emitting
//!   already-processed events;
//! - fans new [`InstallEvent`]s out to every `Topic::Events` subscriber;
//! - records reliability records (crashes, failed units, out-of-memory
//!   kills, kernel faults, unexpected shutdowns) from the systemd journal
//!   in its own loop (see `reliability/`).
//!
//! PackageKit is handled separately from the generic per-source loop: it
//! never contributes inventory (see `packagekit.rs`), it only wakes every
//! other source's loop immediately via a shared `global_rescan` signal.

mod appimage;
mod dnf;
mod dpkg;
mod exec;
mod flatpak;
mod packagekit;
mod pacman;
mod reliability;
mod rpm_ostree;
mod snap;
mod watch;
mod zypper;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use tokio::sync::{broadcast, mpsc, watch as watch_channel, Notify};
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::time::now_unix_ms;
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::installs::{
    Command, ConfigureCommand, Event, InstallEvent, InstallsCapabilities, InstallsSettings,
    PackageKey, PackageRecord, PackageSourceKind, ReadCommand, Response, SourceAvailability,
    SourceStatus, TimestampPrecision, Topic, PILLAR,
};

use self::appimage::AppImageSource;
use self::dnf::DnfSource;
use self::dpkg::DpkgSource;
use self::flatpak::FlatpakSource;
use self::packagekit::PackageKitSource;
use self::pacman::PacmanSource;
use self::reliability::ReliabilityMonitor;
use self::rpm_ostree::RpmOstreeSource;
use self::snap::SnapSource;
use self::zypper::ZypperSource;

use super::common::{ChangeStrategy, InstallsPersistence, InventoryDiff, PackageSource};
use crate::error::SourceError;
use crate::installs::command::Stalls;
use crate::service::{
    settings_key, AlertSink, BackendContext, BuildError, Pacer, PillarBackend, PillarBuildContext,
    PillarParts,
};

/// How often each source is re-checked even without a change signal.
const POLL_INTERVAL: Duration = Duration::from_secs(30);

/// Journal sources only re-read their full inventory this often when
/// nothing signalled a change, since listing every package is expensive.
const INVENTORY_REFRESH_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// A source's own change signal is held back this long so one package
/// transaction, which touches its log many times, causes a single reconcile.
const SIGNAL_COALESCE: Duration = Duration::from_secs(3);

/// How long a source's detected status is reused before probing it again.
const DETECT_CACHE_TTL: Duration = Duration::from_secs(60);

/// Most consecutive reliability reads in one wake while the journal keeps
/// returning full batches.
const MAX_RELIABILITY_CATCH_UP_READS: usize = 20;

/// Previous boots only appear after a reboot, which restarts the agent, so
/// the boot history is checked at start and then rarely.
const BOOT_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// How far apart a journal's removal and install of one package family may
/// be and still count as one package-manager transaction.
const TRANSACTION_WINDOW_MS: i64 = 120_000;

/// Collapses a journal batch's removal plus install of one package family
/// (kernel ABI bumps, t64 library renames, installonly kernel rotation) into
/// one update; see [`InventoryDiff::pair_updates`].
fn pair_transactions(events: Vec<InstallEvent>) -> Vec<InstallEvent> {
    InventoryDiff::pair_updates(events, Some(TRANSACTION_WINDOW_MS))
}

pub fn build(
    ctx: &PillarBuildContext,
    store: Arc<dyn InstallsPersistence>,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    let candidates: Vec<Arc<dyn PackageSource>> = vec![
        Arc::new(DpkgSource::new()),
        Arc::new(DnfSource::new()),
        Arc::new(PacmanSource::new()),
        Arc::new(ZypperSource::new()),
        Arc::new(SnapSource::new()),
        Arc::new(FlatpakSource::new()),
        Arc::new(AppImageSource::new()),
        Arc::new(RpmOstreeSource::new()),
    ];
    // Only sources that detect successfully on this system are registered;
    // an absent optional/enhanced source (rpm-ostree on a non-ostree
    // system) never blocks the others.
    let sources: Vec<Arc<dyn PackageSource>> = candidates
        .into_iter()
        .filter(|source| {
            !matches!(
                source.detect().availability,
                SourceAvailability::Unavailable { .. }
            )
        })
        .collect();
    let packagekit = Arc::new(PackageKitSource::new());

    let (events_tx, _) = broadcast::channel(256);
    let (stop_tx, stop_rx) = watch_channel::channel(false);

    let shared = Arc::new(Shared {
        sources,
        packagekit,
        store,
        diff: InventoryDiff::new(),
        events_tx,
        alerts: ctx.alerts.for_source(),
        snapshot_seen: Mutex::new(Vec::new()),
        detect_cache: DetectCache::default(),
        global_rescan: Arc::new(Notify::new()),
        reliability: Arc::new(ReliabilityMonitor::system()),
    });

    let backend = LinuxInstallsBackend {
        shared: shared.clone(),
        settings: ctx.settings.clone(),
    };
    let collector = Arc::new(LinuxInstallsCollector {
        shared,
        privilege_mode: ctx.privilege_mode,
        stop_tx,
        stop_rx,
        started: RwLock::new(false),
    });

    Ok(PillarParts::new(backend).with_collector(collector))
}

/// State shared between the [`PillarBackend`] (answers commands) and the
/// [`Collector`] (runs the background reconcile loops).
struct Shared {
    sources: Vec<Arc<dyn PackageSource>>,
    packagekit: Arc<PackageKitSource>,
    store: Arc<dyn InstallsPersistence>,
    diff: InventoryDiff,
    events_tx: broadcast::Sender<Event>,
    alerts: AlertSink,
    /// Snapshot sources already reconciled by this process; an empty stored
    /// inventory only marks a first run before the first reconcile.
    snapshot_seen: Mutex<Vec<PackageSourceKind>>,
    detect_cache: DetectCache,
    /// Notified by the PackageKit watcher; wakes every other source's loop
    /// for an immediate re-check instead of waiting for `POLL_INTERVAL`.
    global_rescan: Arc<Notify>,
    reliability: Arc<ReliabilityMonitor>,
}

/// Detected source statuses reused for [`DETECT_CACHE_TTL`], so capability
/// and health reads do not probe every package manager each time.
#[derive(Default)]
struct DetectCache {
    detected: Mutex<HashMap<PackageSourceKind, (Instant, SourceStatus)>>,
    /// Applied over the cached status, which only says what `detect` found.
    stalls: Stalls,
}

impl DetectCache {
    fn status(&self, source: &dyn PackageSource) -> SourceStatus {
        self.stalls.apply(self.detected(source))
    }

    fn detected(&self, source: &dyn PackageSource) -> SourceStatus {
        let kind = source.kind();
        let mut cache = self.detected.lock();
        if let Some((at, status)) = cache.get(&kind) {
            if at.elapsed() < DETECT_CACHE_TTL {
                return status.clone();
            }
        }
        let status = source.detect();
        cache.insert(kind, (Instant::now(), status.clone()));
        status
    }
}

/// Per-source memory of one reconcile loop.
#[derive(Default)]
struct SourceState {
    last_refresh: Option<Instant>,
    /// The inventory last written to, or read from, the store.
    inventory: Option<Vec<PackageRecord>>,
}

/// Whether both inventories hold the same packages at the same versions.
fn same_inventory(previous: &[PackageRecord], current: &[PackageRecord]) -> bool {
    fn signature(records: &[PackageRecord]) -> Vec<(&PackageKey, Option<&str>)> {
        let mut signature: Vec<_> = records
            .iter()
            .map(|record| (&record.key, record.version.as_deref()))
            .collect();
        signature.sort();
        signature
    }
    previous.len() == current.len() && signature(previous) == signature(current)
}

impl Shared {
    /// Publishes detected changes to live subscribers and, unless they are a
    /// first-run baseline (history replay), to the alert engine. A baseline
    /// reaches subscribers as one event, since they reload from the store.
    async fn publish(&self, events: Vec<InstallEvent>, baseline: bool) {
        if baseline {
            if let Some(summary) = events.into_iter().next_back() {
                let _ = self.events_tx.send(Event::Install(Box::new(summary)));
            }
            return;
        }
        let mut pacer = Pacer::default();
        for event in events {
            let input = AlertInput::Install(Box::new(event.clone()));
            self.alerts.emit_paced(input, &mut pacer).await;
            let _ = self.events_tx.send(Event::Install(Box::new(event)));
        }
    }

    /// Lets the next reconcile of `kind` treat an empty store as a first run
    /// again, after its baseline could not be recorded.
    fn forget_first_snapshot(&self, kind: &PackageSourceKind) {
        self.snapshot_seen.lock().retain(|seen| seen != kind);
    }

    /// True the first time this process reconciles `kind` when nothing was
    /// stored before.
    fn first_snapshot(&self, kind: &PackageSourceKind, stored_empty: bool) -> bool {
        let mut seen = self.snapshot_seen.lock();
        if seen.contains(kind) {
            return false;
        }
        seen.push(kind.clone());
        stored_empty
    }

    fn matching_sources<'a>(
        &'a self,
        filter: Option<&'a PackageSourceKind>,
    ) -> impl Iterator<Item = &'a Arc<dyn PackageSource>> {
        self.sources
            .iter()
            .filter(move |s| filter.is_none_or(|f| s.kind() == *f))
    }

    async fn capabilities(&self) -> InstallsCapabilities {
        let mut sources: Vec<SourceStatus> = self
            .sources
            .iter()
            .map(|s| self.detect_cache.status(s.as_ref()))
            .collect();
        sources.push(self.detect_cache.status(self.packagekit.as_ref()));
        let reliability = self.reliability.statuses().await;
        let reliability_available = ReliabilityMonitor::available(&reliability);
        sources.extend(reliability);
        InstallsCapabilities {
            sources,
            other_users_visible: false,
            reliability_available,
        }
    }
}

async fn reconcile_snapshot(
    source: &Arc<dyn PackageSource>,
    shared: &Shared,
    state: &mut SourceState,
) {
    let kind = source.kind();
    let stored;
    let previous: &[PackageRecord] = match state.inventory.as_deref() {
        Some(previous) => previous,
        None => {
            stored = shared.store.load_inventory(&kind).await.unwrap_or_default();
            &stored
        }
    };
    let baseline = shared.first_snapshot(&kind, previous.is_empty());
    let listed = source.inventory().await;
    shared.detect_cache.stalls.record(&kind, &listed);
    let Ok(current) = listed else {
        // Still a first run: the next listing must not report every package
        // as newly installed.
        if baseline {
            shared.forget_first_snapshot(&kind);
        }
        return;
    };
    let events = shared.diff.diff(
        previous,
        &current,
        now_unix_ms(),
        if baseline {
            TimestampPrecision::ApproximateAtStartup
        } else {
            TimestampPrecision::Detected
        },
        &kind,
    );
    if !events.is_empty() && shared.store.record_events(events.clone()).await.is_err() {
        // Neither the events nor the new inventory are stored, so the next
        // reconcile finds the same difference again.
        if baseline {
            shared.forget_first_snapshot(&kind);
        }
        return;
    }
    // Publishing a burst takes a while; stopping in between must not record
    // the same events again at the next start.
    store_inventory(&kind, shared, state, current).await;
    shared.publish(events, baseline).await;
}

/// Writes `current` to the store unless it holds the same packages and
/// versions as what is already there.
async fn store_inventory(
    kind: &PackageSourceKind,
    shared: &Shared,
    state: &mut SourceState,
    current: Vec<PackageRecord>,
) {
    let unchanged = state
        .inventory
        .as_deref()
        .is_some_and(|previous| same_inventory(previous, &current));
    if !unchanged
        && shared
            .store
            .save_inventory(kind, current.clone())
            .await
            .is_err()
    {
        return;
    }
    state.inventory = Some(current);
}

/// Stores a fresh full inventory for `source` so the inventory read has data
/// even when the change journal never produces a snapshot diff.
async fn refresh_inventory(
    source: &Arc<dyn PackageSource>,
    shared: &Shared,
    state: &mut SourceState,
) {
    let listed = source.inventory().await;
    shared.detect_cache.stalls.record(&source.kind(), &listed);
    if let Ok(current) = listed {
        store_inventory(&source.kind(), shared, state, current).await;
    }
}

/// Returns true when the journal delivered events, meaning the stored
/// inventory is now stale.
async fn reconcile_journal(
    source: &Arc<dyn PackageSource>,
    shared: &Shared,
    state: &mut SourceState,
) -> bool {
    let kind = source.kind();
    let mut changed = false;
    let cursor = shared.store.load_cursor(&kind).await.ok().flatten();
    // Without a stored cursor the journal replays history from before the
    // agent first ran.
    let baseline = cursor.is_none();
    match source.read_journal(cursor.as_deref()).await {
        Ok(batch) => {
            if !batch.events.is_empty() {
                // The cursor stays put when the events are not stored, so the
                // next read returns them again.
                if shared
                    .store
                    .record_events(batch.events.clone())
                    .await
                    .is_err()
                {
                    return false;
                }
                changed = true;
            }
            if let Some(cursor) = batch.cursor {
                let _ = shared.store.save_cursor(&kind, cursor).await;
            }
            shared.publish(batch.events, baseline).await;
        }
        // No journal available right now (e.g. dnf built without the
        // `rusqlite` feature) - degrade to snapshot diffing rather than
        // producing no events at all.
        Err(SourceError::Unsupported) => reconcile_snapshot(source, shared, state).await,
        Err(_) => { /* transient failure; retried on the next tick */ }
    }
    changed
}

/// Reconciles one source. `force_inventory` requests a stored inventory
/// refresh for journal sources (first run, rescan); otherwise it is
/// refreshed after journal events or once `INVENTORY_REFRESH_INTERVAL` has
/// passed.
async fn reconcile(
    source: &Arc<dyn PackageSource>,
    shared: &Shared,
    state: &mut SourceState,
    force_inventory: bool,
) {
    match source.strategy() {
        ChangeStrategy::Journal => {
            let changed = reconcile_journal(source, shared, state).await;
            let stale = state
                .last_refresh
                .is_none_or(|at| at.elapsed() >= INVENTORY_REFRESH_INTERVAL);
            if changed || force_inventory || stale {
                refresh_inventory(source, shared, state).await;
                state.last_refresh = Some(Instant::now());
            }
        }
        ChangeStrategy::Snapshot => reconcile_snapshot(source, shared, state).await,
    }
}

/// Waits out `SIGNAL_COALESCE` after a change signal and absorbs the signals
/// that arrived meanwhile.
async fn settle_signal(signal: Option<&Arc<Notify>>) {
    tokio::time::sleep(SIGNAL_COALESCE).await;
    if let Some(signal) = signal {
        let _ = tokio::time::timeout(Duration::ZERO, signal.notified()).await;
    }
}

async fn run_source_loop(
    source: Arc<dyn PackageSource>,
    shared: Arc<Shared>,
    mut stop_rx: watch_channel::Receiver<bool>,
) {
    let mut state = SourceState::default();
    let mut force_inventory = true;
    loop {
        reconcile(&source, &shared, &mut state, force_inventory).await;
        force_inventory = false;
        let own_signal = source.change_signal();
        tokio::select! {
            _ = wait_for(own_signal.as_ref()) => {
                tokio::select! {
                    _ = settle_signal(own_signal.as_ref()) => {}
                    _ = stop_rx.changed() => {}
                }
            }
            _ = shared.global_rescan.notified() => { force_inventory = true; }
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
            result = stop_rx.changed() => {
                if result.is_err() || *stop_rx.borrow() {
                    return;
                }
            }
        }
        if *stop_rx.borrow() {
            return;
        }
    }
}

/// Reads new journal reliability records every poll (or on a rescan) and
/// checks the boot history at start and every `BOOT_CHECK_INTERVAL`.
async fn run_reliability_loop(shared: Arc<Shared>, mut stop_rx: watch_channel::Receiver<bool>) {
    let mut last_boot_check: Option<Instant> = None;
    loop {
        for _ in 0..MAX_RELIABILITY_CATCH_UP_READS {
            if !shared.reliability.sync_journal(shared.store.as_ref()).await {
                break;
            }
        }
        if last_boot_check.is_none_or(|at| at.elapsed() >= BOOT_CHECK_INTERVAL) {
            shared
                .reliability
                .sync_boots(shared.store.as_ref(), now_unix_ms())
                .await;
            last_boot_check = Some(Instant::now());
        }
        tokio::select! {
            _ = shared.global_rescan.notified() => {}
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
            result = stop_rx.changed() => {
                if result.is_err() || *stop_rx.borrow() {
                    return;
                }
            }
        }
        if *stop_rx.borrow() {
            return;
        }
    }
}

async fn wait_for(signal: Option<&Arc<Notify>>) {
    match signal {
        Some(signal) => signal.notified().await,
        None => std::future::pending().await,
    }
}

/// Forwards PackageKit's D-Bus signal into `global_rescan`, waking every
/// other source's loop immediately. See `packagekit.rs` for why this is
/// handled separately from the generic per-source loop.
async fn run_packagekit_forwarder(
    packagekit: Arc<PackageKitSource>,
    global_rescan: Arc<Notify>,
    mut stop_rx: watch_channel::Receiver<bool>,
) {
    // Best-effort: if there's no D-Bus system bus (e.g. most minimal
    // containers) this simply never fires again; every other source still
    // polls on its own `POLL_INTERVAL`.
    let _ = packagekit.spawn_watch().await;
    let Some(signal) = PackageSource::change_signal(packagekit.as_ref()) else {
        return;
    };
    loop {
        tokio::select! {
            _ = signal.notified() => {
                global_rescan.notify_waiters();
            }
            result = stop_rx.changed() => {
                if result.is_err() || *stop_rx.borrow() {
                    return;
                }
            }
        }
    }
}

/// Relays broadcast events to one subscriber. A subscriber that fell behind
/// loses the overwritten events but keeps its subscription; it ends only when
/// the broadcast closes or the receiver is dropped.
async fn forward_events(mut source: broadcast::Receiver<Event>, tx: mpsc::Sender<Event>) {
    loop {
        match source.recv().await {
            Ok(event) => {
                if tx.send(event).await.is_err() {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

struct LinuxInstallsCollector {
    shared: Arc<Shared>,
    privilege_mode: PrivilegeMode,
    stop_tx: watch_channel::Sender<bool>,
    stop_rx: watch_channel::Receiver<bool>,
    started: RwLock<bool>,
}

#[async_trait]
impl Collector for LinuxInstallsCollector {
    fn name(&self) -> &str {
        "installs.linux"
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.privilege_mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        if *self.started.read() {
            return Err(CollectorError::StartFailed {
                name: self.name().to_string(),
                reason: "already started".into(),
            });
        }
        let _ = self.stop_tx.send(false);
        for source in self.shared.sources.clone() {
            tokio::spawn(run_source_loop(
                source,
                self.shared.clone(),
                self.stop_rx.clone(),
            ));
        }
        if self.shared.reliability.enabled() {
            tokio::spawn(run_reliability_loop(
                self.shared.clone(),
                self.stop_rx.clone(),
            ));
        }
        tokio::spawn(run_packagekit_forwarder(
            self.shared.packagekit.clone(),
            self.shared.global_rescan.clone(),
            self.stop_rx.clone(),
        ));
        *self.started.write() = true;
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        let _ = self.stop_tx.send(true);
        *self.started.write() = false;
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        if !*self.started.read() {
            return CollectorHealth::Unavailable {
                reason: "not started".into(),
            };
        }
        let mut faults = Vec::new();
        let mut limits = Vec::new();
        for source in &self.shared.sources {
            if let SourceAvailability::Degraded { reason } = self
                .shared
                .detect_cache
                .status(source.as_ref())
                .availability
            {
                let note = format!("{:?}: {reason}", source.kind());
                let stalled = self.shared.detect_cache.stalls.contains(&source.kind());
                if source.degraded_by_design() && !stalled {
                    limits.push(note);
                } else {
                    faults.push(note);
                }
            }
        }
        if !faults.is_empty() {
            // Limitations stay in the text so it still lists every shortfall.
            faults.extend(limits);
            CollectorHealth::Degraded {
                reason: faults.join("; "),
            }
        } else if !limits.is_empty() {
            CollectorHealth::unsupported(limits.join("; "))
        } else {
            CollectorHealth::Healthy
        }
    }
}

struct LinuxInstallsBackend {
    shared: Arc<Shared>,
    settings: Arc<dyn crate::service::SettingsStore>,
}

#[async_trait]
impl PillarBackend for LinuxInstallsBackend {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        match command {
            Command::Read(ReadCommand::Inventory { source }) => {
                let mut all = Vec::new();
                for s in self.shared.matching_sources(source.as_ref()) {
                    all.extend(self.shared.store.load_inventory(&s.kind()).await?);
                }
                Ok(Response::Inventory(InventoryDiff::merge(all)))
            }
            Command::Read(ReadCommand::Events { query, source }) => {
                let events = self.shared.store.query_events(query, source).await?;
                Ok(Response::Events(events))
            }
            Command::Read(ReadCommand::Capabilities) => {
                Ok(Response::Capabilities(self.shared.capabilities().await))
            }
            Command::Read(ReadCommand::Reliability { query }) => Ok(Response::Reliability(
                self.shared.store.query_reliability(query).await?,
            )),
            Command::Read(ReadCommand::Settings) => {
                let settings: InstallsSettings = self
                    .settings
                    .load_or_default(&settings_key(PILLAR, "settings"))
                    .await?;
                Ok(Response::Settings(settings.clamped()))
            }
            Command::Configure(ConfigureCommand::SetSettings(settings)) => {
                settings
                    .validate()
                    .map_err(|reason| RemoteError::new(ErrorCode::BadRequest, reason))?;
                self.settings
                    .save_typed(&settings_key(PILLAR, "settings"), &settings)
                    .await?;
                Ok(Response::Ack)
            }
            Command::Configure(ConfigureCommand::Rescan) => {
                for source in &self.shared.sources {
                    if let Some(signal) = source.change_signal() {
                        signal.notify_one();
                    }
                }
                self.shared.global_rescan.notify_waiters();
                Ok(Response::Ack)
            }
        }
    }

    async fn subscribe(
        &self,
        _topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let source = self.shared.events_tx.subscribe();
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(forward_events(source, tx));
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installs::common::persist::InstallsPersistence;
    use crate::installs::common::{
        InstallEvent, InstallEventKind, PackageKey, PackageRecord, SourceStatus,
    };
    use crate::installs::linux::exec::FixedCommandRunner;
    use crate::service::MemorySettingsStore;
    use std::sync::atomic::Ordering;
    use tokio::sync::Mutex as AsyncMutex;
    use uplink_proto::query::EventQuery;

    struct FakeSource {
        kind: PackageSourceKind,
        strategy: ChangeStrategy,
        inventory: AsyncMutex<Vec<PackageRecord>>,
        journal: AsyncMutex<Vec<InstallEvent>>,
        signal: Arc<Notify>,
    }

    impl FakeSource {
        fn new(kind: PackageSourceKind, strategy: ChangeStrategy) -> Arc<Self> {
            Arc::new(Self {
                kind,
                strategy,
                inventory: AsyncMutex::new(Vec::new()),
                journal: AsyncMutex::new(Vec::new()),
                signal: Arc::new(Notify::new()),
            })
        }
    }

    #[async_trait]
    impl PackageSource for FakeSource {
        fn kind(&self) -> PackageSourceKind {
            self.kind.clone()
        }
        fn detect(&self) -> SourceStatus {
            SourceStatus {
                source: self.kind(),
                availability: SourceAvailability::Available,
                live_changes: true,
            }
        }
        fn strategy(&self) -> ChangeStrategy {
            self.strategy
        }
        async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
            Ok(self.inventory.lock().await.clone())
        }
        async fn read_journal(
            &self,
            _cursor: Option<&str>,
        ) -> Result<crate::installs::common::JournalBatch, SourceError> {
            if self.strategy == ChangeStrategy::Journal {
                return Ok(crate::installs::common::JournalBatch {
                    events: std::mem::take(&mut *self.journal.lock().await),
                    cursor: Some("cursor".into()),
                });
            }
            Err(SourceError::Unsupported)
        }
        fn change_signal(&self) -> Option<Arc<Notify>> {
            Some(self.signal.clone())
        }
    }

    #[derive(Default)]
    struct MemoryStore {
        inventories: AsyncMutex<HashMap<String, Vec<PackageRecord>>>,
        events: AsyncMutex<Vec<InstallEvent>>,
        cursor: AsyncMutex<Option<String>>,
        fail_record_events: std::sync::atomic::AtomicBool,
        inventory_saves: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl InstallsPersistence for MemoryStore {
        async fn record_events(
            &self,
            events: Vec<InstallEvent>,
        ) -> Result<(), crate::error::PersistError> {
            if self.fail_record_events.load(Ordering::SeqCst) {
                return Err(crate::error::PersistError("disk full".into()));
            }
            self.events.lock().await.extend(events);
            Ok(())
        }
        async fn query_events(
            &self,
            _query: EventQuery,
            _source: Option<PackageSourceKind>,
        ) -> Result<Vec<InstallEvent>, crate::error::PersistError> {
            Ok(self.events.lock().await.clone())
        }
        async fn load_inventory(
            &self,
            source: &PackageSourceKind,
        ) -> Result<Vec<PackageRecord>, crate::error::PersistError> {
            Ok(self
                .inventories
                .lock()
                .await
                .get(source.label())
                .cloned()
                .unwrap_or_default())
        }
        async fn save_inventory(
            &self,
            source: &PackageSourceKind,
            records: Vec<PackageRecord>,
        ) -> Result<(), crate::error::PersistError> {
            self.inventory_saves.fetch_add(1, Ordering::SeqCst);
            self.inventories
                .lock()
                .await
                .insert(source.label().to_string(), records);
            Ok(())
        }
        async fn load_cursor(
            &self,
            _source: &PackageSourceKind,
        ) -> Result<Option<String>, crate::error::PersistError> {
            Ok(self.cursor.lock().await.clone())
        }
        async fn save_cursor(
            &self,
            _source: &PackageSourceKind,
            cursor: String,
        ) -> Result<(), crate::error::PersistError> {
            *self.cursor.lock().await = Some(cursor);
            Ok(())
        }
    }

    #[tokio::test]
    async fn snapshot_reconcile_persists_events_and_new_baseline() {
        let concrete = FakeSource::new(PackageSourceKind::Flatpak, ChangeStrategy::Snapshot);
        let source: Arc<dyn PackageSource> = concrete.clone();
        let store = Arc::new(MemoryStore::default());
        let (events_tx, mut rx) = broadcast::channel(16);
        let shared = Shared {
            sources: vec![source.clone()],
            packagekit: Arc::new(PackageKitSource::new()),
            store: store.clone(),
            diff: InventoryDiff::new(),
            events_tx,
            alerts: AlertSink::disconnected(),
            snapshot_seen: Mutex::new(Vec::new()),
            detect_cache: DetectCache::default(),
            global_rescan: Arc::new(Notify::new()),
            reliability: unreadable_journal(),
        };

        // First reconcile: nothing installed yet -> no events.
        reconcile(&source, &shared, &mut SourceState::default(), false).await;
        assert!(store.events.lock().await.is_empty());

        // Simulate an install appearing in the next poll.
        concrete.inventory.lock().await.push(PackageRecord::new(
            PackageKey::source_name(&PackageSourceKind::Flatpak, "org.example.App"),
            "org.example.App",
            PackageSourceKind::Flatpak,
        ));

        reconcile(&source, &shared, &mut SourceState::default(), false).await;
        assert_eq!(store.events.lock().await.len(), 1);
        let received = rx.try_recv().unwrap();
        match received {
            Event::Install(event) => assert_eq!(event.kind, InstallEventKind::Installed),
            _ => panic!("expected an install event"),
        }
    }

    #[tokio::test]
    async fn journal_reconcile_stores_the_inventory_until_a_rescan() {
        let concrete = FakeSource::new(PackageSourceKind::Dpkg, ChangeStrategy::Journal);
        concrete.inventory.lock().await.push(PackageRecord::new(
            PackageKey::source_name(&PackageSourceKind::Dpkg, "curl"),
            "curl",
            PackageSourceKind::Dpkg,
        ));
        let source: Arc<dyn PackageSource> = concrete.clone();
        let store = Arc::new(MemoryStore::default());
        let shared = Shared {
            sources: vec![source.clone()],
            packagekit: Arc::new(PackageKitSource::new()),
            store: store.clone(),
            diff: InventoryDiff::new(),
            events_tx: broadcast::channel(4).0,
            alerts: AlertSink::disconnected(),
            snapshot_seen: Mutex::new(Vec::new()),
            detect_cache: DetectCache::default(),
            global_rescan: Arc::new(Notify::new()),
            reliability: unreadable_journal(),
        };
        let dpkg = PackageSourceKind::Dpkg;
        let mut state = SourceState::default();

        reconcile(&source, &shared, &mut state, false).await;
        assert_eq!(store.load_inventory(&dpkg).await.unwrap().len(), 1);
        assert!(state.last_refresh.is_some());

        // A recent refresh without a change signal leaves the store alone.
        concrete.inventory.lock().await.clear();
        reconcile(&source, &shared, &mut state, false).await;
        assert_eq!(store.load_inventory(&dpkg).await.unwrap().len(), 1);

        // An explicit rescan refreshes it.
        reconcile(&source, &shared, &mut state, true).await;
        assert!(store.load_inventory(&dpkg).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn journal_sources_never_diff_their_inventory_into_events() {
        let concrete = FakeSource::new(PackageSourceKind::Dpkg, ChangeStrategy::Journal);
        let record = |name: &str, version: &str| {
            let mut record = PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::Dpkg, name),
                name,
                PackageSourceKind::Dpkg,
            );
            record.version = Some(version.into());
            record
        };
        concrete
            .inventory
            .lock()
            .await
            .push(record("curl", "8.5.0-1"));
        let source: Arc<dyn PackageSource> = concrete.clone();
        let store = Arc::new(MemoryStore::default());
        let (shared, mut alerts) = shared_with_alerts(&source, store.clone());
        let mut state = SourceState::default();

        reconcile(&source, &shared, &mut state, true).await;
        // The journal already reported these changes; the forced inventory
        // refresh must only store the new snapshot.
        *concrete.inventory.lock().await = vec![record("curl", "8.5.0-2"), record("jq", "1.7")];
        reconcile(&source, &shared, &mut state, true).await;

        assert!(store.events.lock().await.is_empty());
        assert!(alerts.try_recv().is_err());
        assert_eq!(
            store
                .load_inventory(&PackageSourceKind::Dpkg)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn journal_transactions_pair_within_the_window_only() {
        let event = |name: &str, version: &str, kind: InstallEventKind, ts: i64| {
            let mut package = PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::Dpkg, name),
                name,
                PackageSourceKind::Dpkg,
            );
            package.version = Some(version.into());
            package.extra.insert("arch".into(), "amd64".into());
            InstallEvent {
                package,
                kind,
                ts_unix_ms: ts,
                precision: TimestampPrecision::Exact,
                detected_by: PackageSourceKind::Dpkg,
            }
        };
        let install = event(
            "linux-image-6.8.0-50-generic",
            "6.8.0-50.51",
            InstallEventKind::Installed,
            0,
        );
        let near = event(
            "linux-image-6.8.0-45-generic",
            "6.8.0-45.45",
            InstallEventKind::Uninstalled,
            TRANSACTION_WINDOW_MS,
        );
        let far = event(
            "linux-image-6.8.0-45-generic",
            "6.8.0-45.45",
            InstallEventKind::Uninstalled,
            TRANSACTION_WINDOW_MS + 1,
        );
        assert_eq!(pair_transactions(vec![install.clone(), near]).len(), 1);
        assert_eq!(pair_transactions(vec![install, far]).len(), 2);
    }

    fn shared_with_alerts(
        source: &Arc<dyn PackageSource>,
        store: Arc<MemoryStore>,
    ) -> (Shared, mpsc::Receiver<AlertInput>) {
        let (tx, rx) = mpsc::channel(16);
        let shared = Shared {
            sources: vec![source.clone()],
            packagekit: Arc::new(PackageKitSource::new()),
            store,
            diff: InventoryDiff::new(),
            events_tx: broadcast::channel(16).0,
            alerts: AlertSink::new(tx),
            snapshot_seen: Mutex::new(Vec::new()),
            detect_cache: DetectCache::default(),
            global_rescan: Arc::new(Notify::new()),
            reliability: unreadable_journal(),
        };
        (shared, rx)
    }

    fn installed(name: &str) -> InstallEvent {
        InstallEvent {
            package: PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::Dpkg, name),
                name,
                PackageSourceKind::Dpkg,
            ),
            kind: InstallEventKind::Installed,
            ts_unix_ms: 1,
            precision: TimestampPrecision::Exact,
            detected_by: PackageSourceKind::Dpkg,
        }
    }

    #[tokio::test]
    async fn journal_history_replay_is_recorded_without_alert_inputs() {
        let concrete = FakeSource::new(PackageSourceKind::Dpkg, ChangeStrategy::Journal);
        concrete.journal.lock().await.push(installed("old"));
        let source: Arc<dyn PackageSource> = concrete.clone();
        let store = Arc::new(MemoryStore::default());
        let (shared, mut alerts) = shared_with_alerts(&source, store.clone());

        reconcile(&source, &shared, &mut SourceState::default(), false).await;
        assert_eq!(store.events.lock().await.len(), 1);
        assert!(alerts.try_recv().is_err());

        concrete.journal.lock().await.push(installed("new"));
        reconcile(&source, &shared, &mut SourceState::default(), false).await;
        assert_eq!(store.events.lock().await.len(), 2);
        match alerts.try_recv().unwrap() {
            AlertInput::Install(event) => assert_eq!(event.package.name, "new"),
            _ => panic!("expected an install alert input"),
        }
        assert!(alerts.try_recv().is_err());
    }

    #[tokio::test]
    async fn snapshot_baseline_is_silent_and_later_changes_reach_the_alert_sink() {
        let concrete = FakeSource::new(PackageSourceKind::Flatpak, ChangeStrategy::Snapshot);
        let record = |name: &str| {
            PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::Flatpak, name),
                name,
                PackageSourceKind::Flatpak,
            )
        };
        concrete.inventory.lock().await.push(record("first"));
        let source: Arc<dyn PackageSource> = concrete.clone();
        let store = Arc::new(MemoryStore::default());
        let (shared, mut alerts) = shared_with_alerts(&source, store.clone());

        reconcile(&source, &shared, &mut SourceState::default(), false).await;
        assert!(alerts.try_recv().is_err());

        concrete.inventory.lock().await.push(record("second"));
        reconcile(&source, &shared, &mut SourceState::default(), false).await;
        assert!(matches!(alerts.try_recv().unwrap(), AlertInput::Install(_)));
    }

    #[tokio::test]
    async fn capabilities_include_packagekit_alongside_detected_sources() {
        let source: Arc<dyn PackageSource> =
            FakeSource::new(PackageSourceKind::Dpkg, ChangeStrategy::Journal);
        let shared = Shared {
            sources: vec![source],
            packagekit: Arc::new(PackageKitSource::new()),
            store: Arc::new(MemoryStore::default()),
            diff: InventoryDiff::new(),
            events_tx: broadcast::channel(4).0,
            alerts: AlertSink::disconnected(),
            snapshot_seen: Mutex::new(Vec::new()),
            detect_cache: DetectCache::default(),
            global_rescan: Arc::new(Notify::new()),
            reliability: unreadable_journal(),
        };
        let capabilities = shared.capabilities().await;
        assert_eq!(capabilities.sources.len(), 3);
        assert!(capabilities
            .sources
            .iter()
            .any(|s| s.source == PackageSourceKind::PackageKit));
    }

    fn shared_with_reliability(reliability: ReliabilityMonitor) -> Shared {
        Shared {
            sources: Vec::new(),
            packagekit: Arc::new(PackageKitSource::new()),
            store: Arc::new(MemoryStore::default()),
            diff: InventoryDiff::new(),
            events_tx: broadcast::channel(4).0,
            alerts: AlertSink::disconnected(),
            snapshot_seen: Mutex::new(Vec::new()),
            detect_cache: DetectCache::default(),
            global_rescan: Arc::new(Notify::new()),
            reliability: Arc::new(reliability),
        }
    }

    #[tokio::test]
    async fn reliability_availability_follows_the_journal_probe() {
        let unreadable = shared_with_reliability(reliability_with(FixedCommandRunner::new()));
        let capabilities = unreadable.capabilities().await;
        assert!(!capabilities.reliability_available);
        let journal = capabilities
            .sources
            .iter()
            .find(|s| s.source == PackageSourceKind::Other("reliability-journal".into()))
            .expect("journal source status");
        assert!(matches!(
            &journal.availability,
            SourceAvailability::Unavailable { reason } if reason.contains("systemd-journal group")
        ));

        let probe = "journalctl -o json -n 1 --no-pager _PID=1 + _TRANSPORT=kernel";
        let entry = r#"{"__CURSOR":"c","_PID":"1","MESSAGE":"Started foo.service."}"#;
        let readable = shared_with_reliability(reliability_with(
            FixedCommandRunner::new().with(probe, entry),
        ));
        assert!(readable.capabilities().await.reliability_available);
    }

    fn reliability_with(runner: FixedCommandRunner) -> ReliabilityMonitor {
        let runner: Arc<dyn exec::CommandRunner> = Arc::new(runner);
        ReliabilityMonitor::new(
            reliability::JournalReliability::new(runner.clone(), true),
            reliability::JournalBoots::new(runner),
        )
    }

    fn unreadable_journal() -> Arc<ReliabilityMonitor> {
        Arc::new(reliability_with(FixedCommandRunner::new()))
    }

    #[tokio::test]
    async fn backend_settings_round_trip_through_the_shared_settings_store() {
        let shared = Arc::new(Shared {
            sources: Vec::new(),
            packagekit: Arc::new(PackageKitSource::new()),
            store: Arc::new(MemoryStore::default()),
            diff: InventoryDiff::new(),
            events_tx: broadcast::channel(4).0,
            alerts: AlertSink::disconnected(),
            snapshot_seen: Mutex::new(Vec::new()),
            detect_cache: DetectCache::default(),
            global_rescan: Arc::new(Notify::new()),
            reliability: unreadable_journal(),
        });
        let backend = LinuxInstallsBackend {
            shared,
            settings: Arc::new(MemorySettingsStore::default()),
        };
        let ctx = BackendContext::in_process();
        let custom = InstallsSettings {
            show_hidden: true,
            ..InstallsSettings::default()
        };
        backend
            .handle(
                Command::Configure(ConfigureCommand::SetSettings(custom.clone())),
                &ctx,
            )
            .await
            .unwrap();
        let response = backend
            .handle(Command::Read(ReadCommand::Settings), &ctx)
            .await
            .unwrap();
        assert_eq!(response, Response::Settings(custom));
    }

    #[tokio::test]
    async fn a_failed_event_write_leaves_the_cursor_and_events_for_the_next_read() {
        let concrete = FakeSource::new(PackageSourceKind::Dpkg, ChangeStrategy::Journal);
        concrete.journal.lock().await.push(installed("curl"));
        let source: Arc<dyn PackageSource> = concrete.clone();
        let store = Arc::new(MemoryStore::default());
        let (shared, mut alerts) = shared_with_alerts(&source, store.clone());
        store.fail_record_events.store(true, Ordering::SeqCst);

        let mut state = SourceState::default();
        reconcile(&source, &shared, &mut state, false).await;

        assert!(store.cursor.lock().await.is_none());
        assert!(store.events.lock().await.is_empty());
        assert!(alerts.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_failed_snapshot_write_stores_no_inventory() {
        let concrete = FakeSource::new(PackageSourceKind::Flatpak, ChangeStrategy::Snapshot);
        let source: Arc<dyn PackageSource> = concrete.clone();
        let store = Arc::new(MemoryStore::default());
        let (shared, _alerts) = shared_with_alerts(&source, store.clone());
        let mut state = SourceState::default();
        reconcile(&source, &shared, &mut state, false).await;
        let saves = store.inventory_saves.load(Ordering::SeqCst);

        concrete.inventory.lock().await.push(PackageRecord::new(
            PackageKey::source_name(&PackageSourceKind::Flatpak, "org.example.App"),
            "org.example.App",
            PackageSourceKind::Flatpak,
        ));
        store.fail_record_events.store(true, Ordering::SeqCst);
        reconcile(&source, &shared, &mut state, false).await;

        assert_eq!(store.inventory_saves.load(Ordering::SeqCst), saves);

        store.fail_record_events.store(false, Ordering::SeqCst);
        reconcile(&source, &shared, &mut state, false).await;
        assert_eq!(store.events.lock().await.len(), 1);
    }

    #[tokio::test]
    async fn an_unchanged_snapshot_is_not_written_again() {
        let concrete = FakeSource::new(PackageSourceKind::Flatpak, ChangeStrategy::Snapshot);
        let record = |version: &str| {
            let mut record = PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::Flatpak, "org.example.App"),
                "org.example.App",
                PackageSourceKind::Flatpak,
            );
            record.version = Some(version.into());
            record
        };
        concrete.inventory.lock().await.push(record("1.0"));
        let source: Arc<dyn PackageSource> = concrete.clone();
        let store = Arc::new(MemoryStore::default());
        let (shared, _alerts) = shared_with_alerts(&source, store.clone());
        let mut state = SourceState::default();

        reconcile(&source, &shared, &mut state, false).await;
        reconcile(&source, &shared, &mut state, false).await;
        reconcile(&source, &shared, &mut state, false).await;
        assert_eq!(store.inventory_saves.load(Ordering::SeqCst), 1);

        *concrete.inventory.lock().await = vec![record("1.1")];
        reconcile(&source, &shared, &mut state, false).await;
        assert_eq!(store.inventory_saves.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_baseline_batch_reaches_subscribers_as_one_event() {
        let concrete = FakeSource::new(PackageSourceKind::Dpkg, ChangeStrategy::Journal);
        for name in ["a", "b", "c"] {
            concrete.journal.lock().await.push(installed(name));
        }
        let source: Arc<dyn PackageSource> = concrete.clone();
        let store = Arc::new(MemoryStore::default());
        let (shared, _alerts) = shared_with_alerts(&source, store.clone());
        let mut rx = shared.events_tx.subscribe();

        reconcile(&source, &shared, &mut SourceState::default(), false).await;

        assert_eq!(store.events.lock().await.len(), 3);
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_subscriber_that_lagged_keeps_receiving() {
        let (events_tx, source) = broadcast::channel(2);
        let (tx, mut rx) = mpsc::channel(8);
        let send = |name: &str| {
            events_tx
                .send(Event::Install(Box::new(installed(name))))
                .unwrap();
        };
        for name in ["a", "b", "c", "d"] {
            send(name);
        }
        let forwarder = tokio::spawn(forward_events(source, tx));

        let name_of = |event: Event| match event {
            Event::Install(event) => event.package.name,
            _ => panic!("expected an install event"),
        };
        assert_eq!(name_of(rx.recv().await.unwrap()), "c");
        assert_eq!(name_of(rx.recv().await.unwrap()), "d");
        send("e");
        assert_eq!(name_of(rx.recv().await.unwrap()), "e");

        drop(events_tx);
        forwarder.await.unwrap();
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn detected_statuses_are_reused_between_capability_reads() {
        struct CountingSource(std::sync::atomic::AtomicUsize);

        #[async_trait]
        impl PackageSource for CountingSource {
            fn kind(&self) -> PackageSourceKind {
                PackageSourceKind::Snap
            }
            fn detect(&self) -> SourceStatus {
                self.0.fetch_add(1, Ordering::SeqCst);
                SourceStatus {
                    source: self.kind(),
                    availability: SourceAvailability::Available,
                    live_changes: false,
                }
            }
            fn strategy(&self) -> ChangeStrategy {
                ChangeStrategy::Snapshot
            }
            async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
                Ok(Vec::new())
            }
        }

        let counting = Arc::new(CountingSource(Default::default()));
        let source: Arc<dyn PackageSource> = counting.clone();
        let (shared, _alerts) = shared_with_alerts(&source, Arc::new(MemoryStore::default()));

        shared.capabilities().await;
        shared.capabilities().await;

        assert_eq!(counting.0.load(Ordering::SeqCst), 1);
    }

    /// A source stuck in one degraded state, by design or not.
    struct DegradedSource {
        kind: PackageSourceKind,
        reason: &'static str,
        by_design: bool,
    }

    #[async_trait]
    impl PackageSource for DegradedSource {
        fn kind(&self) -> PackageSourceKind {
            self.kind.clone()
        }
        fn detect(&self) -> SourceStatus {
            SourceStatus {
                source: self.kind(),
                availability: SourceAvailability::Degraded {
                    reason: self.reason.into(),
                },
                live_changes: false,
            }
        }
        fn degraded_by_design(&self) -> bool {
            self.by_design
        }
        fn strategy(&self) -> ChangeStrategy {
            ChangeStrategy::Snapshot
        }
        async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
            Ok(Vec::new())
        }
    }

    fn started_collector(sources: Vec<Arc<dyn PackageSource>>) -> LinuxInstallsCollector {
        let (stop_tx, stop_rx) = watch_channel::channel(false);
        LinuxInstallsCollector {
            shared: Arc::new(Shared {
                sources,
                packagekit: Arc::new(PackageKitSource::new()),
                store: Arc::new(MemoryStore::default()),
                diff: InventoryDiff::new(),
                events_tx: broadcast::channel(4).0,
                alerts: AlertSink::disconnected(),
                snapshot_seen: Mutex::new(Vec::new()),
                detect_cache: DetectCache::default(),
                global_rescan: Arc::new(Notify::new()),
                reliability: unreadable_journal(),
            }),
            privilege_mode: PrivilegeMode::Privileged,
            stop_tx,
            stop_rx,
            started: RwLock::new(true),
        }
    }

    fn degraded_source(
        kind: PackageSourceKind,
        reason: &'static str,
        by_design: bool,
    ) -> Arc<dyn PackageSource> {
        Arc::new(DegradedSource {
            kind,
            reason,
            by_design,
        })
    }

    #[test]
    fn a_source_degraded_by_design_reports_unsupported() {
        let collector = started_collector(vec![
            FakeSource::new(PackageSourceKind::Dpkg, ChangeStrategy::Journal)
                as Arc<dyn PackageSource>,
            degraded_source(PackageSourceKind::Dnf, "no dnf history in this build", true),
        ]);
        assert_eq!(
            collector.health(),
            CollectorHealth::unsupported("Dnf: no dnf history in this build")
        );
    }

    #[test]
    fn a_faulty_source_still_reports_degraded_with_every_reason() {
        let collector = started_collector(vec![
            degraded_source(PackageSourceKind::Dnf, "no dnf history in this build", true),
            degraded_source(PackageSourceKind::Pacman, "log unreadable", false),
        ]);
        assert_eq!(
            collector.health(),
            CollectorHealth::Degraded {
                reason: "Pacman: log unreadable; Dnf: no dnf history in this build".into()
            }
        );
    }
}
