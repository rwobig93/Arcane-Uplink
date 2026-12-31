//! Orchestration: wires the registry, MSI log, MSIX and attribution modules
//! together behind one [`PillarBackend`]/[`Collector`] pair (`Inner`
//! implements both, shared via one `Arc` - see [`build`]).
//!
//! One diff cycle ([`Inner::run_cycle`]): gather every [`PackageSource`]'s
//! current inventory, label the registry snapshot with
//! winget/Chocolatey/Scoop attribution, diff the combined snapshot against
//! the persisted one with `common::InventoryDiff` (single dedup/merge point,
//! never forked), correlate MSI log events onto the result, hold registry
//! removals in `common::RemovalHold` until a reinstall claims them or the
//! hold expires, persist, then broadcast to subscribers.
//!
//! Change signals are debounced with `common::Settle` so a scan never lands
//! between an updater deleting an uninstall entry and writing the new one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use tokio::sync::{broadcast, mpsc, watch, Notify};
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::time::now_unix_ms;
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::installs::{
    Command, ConfigureCommand, Event, InstallEvent, InstallsCapabilities, InstallsSettings,
    PackageRecord, PackageSourceKind, ReadCommand, Response, SourceAvailability, SourceStatus,
    TimestampPrecision, Topic, PILLAR,
};
use uplink_proto::query::UnixMs;

use crate::error::SourceError;
use crate::installs::common::pending::REMOVAL_HOLD;
use crate::installs::common::{
    InstallsPersistence, InventoryDiff, PackageSource, RemovalHold, Settle,
};
use crate::service::{
    settings_key, AlertSink, BackendContext, BuildError, Pacer, PillarBackend, PillarBuildContext,
    PillarParts,
};

use super::attribution;
use super::msi_log::{self, MsiLogWatcher};
use super::msix::{self, MsixSource};
use super::registry::RegistrySource;
use super::reliability::{self, Coalescer, ReliabilityLog};

/// How close an MSI log event's timestamp must be to a registry-diff event
/// to be treated as the same change (see [`msi_log::correlate`]).
const MSI_CORRELATION_WINDOW_MS: i64 = 30_000;
/// Safety-net re-scan interval on top of the registry/MSIX change watchers -
/// also when winget/Chocolatey/Scoop attribution is refreshed.
const RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);
/// Persistence cursor holding the removals that wait for a reinstall.
const PENDING_REMOVALS_CURSOR: &str = "pending-removals";

/// Held removals: visible registry entries only, since updaters delete and
/// re-create those (MSIX keeps its key across updates).
fn removal_hold() -> RemovalHold {
    RemovalHold::new(
        PackageSourceKind::Other(PENDING_REMOVALS_CURSOR.into()),
        REMOVAL_HOLD,
        |event| event.package.source == PackageSourceKind::WindowsRegistry && !event.package.hidden,
    )
}

pub fn build(
    ctx: &PillarBuildContext,
    store: Arc<dyn InstallsPersistence>,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    let privileged = matches!(ctx.privilege_mode, PrivilegeMode::Privileged);
    let registry = Arc::new(RegistrySource::new(privileged));
    let msix = Arc::new(MsixSource::new());
    let registry_signal = registry.change_signal();
    let msix_signal = msix.change_signal();
    let sources: Vec<Arc<dyn PackageSource>> = vec![registry, msix.clone()];
    let msi = MsiLogWatcher::start().ok(); // best-effort, see module doc

    let (events_tx, _) = broadcast::channel(256);
    let (stop_tx, _) = watch::channel(false);

    let inner = Arc::new(Inner {
        ctx: ctx.clone(),
        store,
        sources,
        registry_signal,
        msix_signal,
        msix,
        msi,
        privileged,
        events_tx,
        settings: RwLock::new(InstallsSettings::default()),
        stop_tx,
        task: Mutex::new(None),
        started: AtomicBool::new(false),
        baselined: AtomicBool::new(false),
        removals: removal_hold(),
        winget: Arc::new(attribution::WingetCache::new(
            Arc::new(attribution::ProcessWingetRunner {
                timeout: attribution::WINGET_TIMEOUT,
                privileged,
            }),
            attribution::WINGET_TTL,
        )),
    });

    let backend: Arc<dyn PillarBackend<Command = Command, Topic = Topic>> = inner.clone();
    let collector: Arc<dyn Collector> = Arc::new(WindowsInstallsCollector(inner));
    Ok(PillarParts {
        backend,
        collectors: vec![collector],
    })
}

struct Inner {
    ctx: PillarBuildContext,
    store: Arc<dyn InstallsPersistence>,
    sources: Vec<Arc<dyn PackageSource>>,
    registry_signal: Option<Arc<Notify>>,
    msix_signal: Option<Arc<Notify>>,
    /// Concrete handle kept alongside `sources` (which only sees it as
    /// `Arc<dyn PackageSource>`) so `run_cycle` can drain its event-log
    /// correlation buffer via [`MsixSource::drain_events`].
    msix: Arc<MsixSource>,
    msi: Option<MsiLogWatcher>,
    privileged: bool,
    events_tx: broadcast::Sender<Event>,
    settings: RwLock<InstallsSettings>,
    stop_tx: watch::Sender<bool>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    started: AtomicBool,
    /// Set after the first cycle; that cycle diffs against an empty store and
    /// would report every installed program as new.
    baselined: AtomicBool,
    removals: RemovalHold,
    winget: Arc<attribution::WingetCache>,
}

/// Sends changes to live subscribers and, unless they are a first-run
/// baseline, to the alert engine. A baseline reaches subscribers as one event,
/// since they reload from the store.
async fn publish_events(
    events_tx: &broadcast::Sender<Event>,
    alerts: &AlertSink,
    events: &[uplink_proto::installs::InstallEvent],
    baseline: bool,
) {
    if baseline {
        if let Some(summary) = events.last() {
            let _ = events_tx.send(Event::Install(Box::new(summary.clone())));
        }
        return;
    }
    let mut pacer = Pacer::default();
    for event in events {
        let input = AlertInput::Install(Box::new(event.clone()));
        alerts.emit_paced(input, &mut pacer).await;
        let _ = events_tx.send(Event::Install(Box::new(event.clone())));
    }
}

/// Runs one cycle's diff events through the removal hold, records what is
/// left and saves every source's inventory as read (an app whose removal is
/// held is still absent from it). Returns the events to publish.
async fn commit_cycle(
    store: &dyn InstallsPersistence,
    removals: &RemovalHold,
    events: Vec<InstallEvent>,
    inventories: Vec<(PackageSourceKind, Vec<PackageRecord>)>,
    now_ms: UnixMs,
) -> Vec<InstallEvent> {
    let events = removals.apply(store, events, now_ms).await;
    if !events.is_empty() {
        let _ = store.record_events(events.clone()).await;
    }
    for (kind, records) in inventories {
        let _ = store.save_inventory(&kind, records).await;
    }
    events
}

impl Inner {
    /// One diff cycle: see module doc.
    async fn run_cycle(
        &self,
        precision: TimestampPrecision,
        detected_by: PackageSourceKind,
    ) -> Result<Vec<InstallEvent>, SourceError> {
        self.run_cycle_at(precision, detected_by, now_unix_ms())
            .await
    }

    /// Records and publishes held removals that are due at `now_ms`.
    async fn release_held_removals(&self, now_ms: UnixMs) {
        let events = self.removals.release_due(self.store.as_ref(), now_ms).await;
        if !events.is_empty() {
            let _ = self.store.record_events(events.clone()).await;
            publish_events(&self.events_tx, &self.ctx.alerts, &events, false).await;
        }
    }

    async fn run_cycle_at(
        &self,
        precision: TimestampPrecision,
        detected_by: PackageSourceKind,
        now_ms: UnixMs,
    ) -> Result<Vec<InstallEvent>, SourceError> {
        let mut previous_all = Vec::new();
        let first_cycle = !self.baselined.swap(true, Ordering::AcqRel);
        let mut per_source_current = Vec::new();
        for source in &self.sources {
            let kind = source.kind();
            let previous = self.store.load_inventory(&kind).await.unwrap_or_default();
            let current = match source.inventory().await {
                Ok(records) => records,
                // A transient read failure isn't an uninstall wave: keep the
                // last known snapshot for this source this cycle instead of
                // diffing against an empty one.
                Err(_) => previous.clone(),
            };
            previous_all.extend(previous);
            per_source_current.push((kind, current));
        }

        if let Some((_, registry_records)) = per_source_current
            .iter_mut()
            .find(|(kind, _)| *kind == PackageSourceKind::WindowsRegistry)
        {
            let installed = attribution::installed_fingerprint(registry_records);
            let cache = self.winget.clone();
            let (winget, chocolatey, scoop) = tokio::task::spawn_blocking(move || {
                let winget = cache.entries(installed);
                let chocolatey =
                    attribution::subdirectory_names(&attribution::default_chocolatey_lib_dir());
                let scoop = attribution::default_scoop_apps_dir()
                    .map(|dir| attribution::subdirectory_names(&dir))
                    .unwrap_or_default();
                (winget, chocolatey, scoop)
            })
            .await
            .unwrap_or_default();
            attribution::apply_labels(registry_records, &winget, &chocolatey, &scoop);
        }

        let current_flat: Vec<_> = per_source_current
            .iter()
            .flat_map(|(_, records)| records.iter().cloned())
            .collect();

        let mut events = InventoryDiff::new().diff(
            &previous_all,
            &current_flat,
            now_ms,
            precision,
            &detected_by,
        );

        if let Some(msi) = &self.msi {
            let msi_events = msi.drain();
            if !msi_events.is_empty() {
                events = msi_log::correlate(events, &msi_events, MSI_CORRELATION_WINDOW_MS);
            }
        }
        let msix_events = self.msix.drain_events();
        if !msix_events.is_empty() {
            events = msix::correlate(events, &msix_events, MSI_CORRELATION_WINDOW_MS);
        }

        let events = commit_cycle(
            self.store.as_ref(),
            &self.removals,
            events,
            per_source_current,
            now_ms,
        )
        .await;
        let baseline = first_cycle && previous_all.is_empty();
        publish_events(&self.events_tx, &self.ctx.alerts, &events, baseline).await;
        self.sync_reliability().await;
        Ok(events)
    }

    /// Appends reliability records from every event log channel newer than
    /// its saved `EventRecordID` cursor. An unreadable channel is skipped
    /// without affecting the others. Cursors advance past records the noise
    /// control drops.
    async fn sync_reliability(&self) {
        let noise_source = reliability::noise_source();
        let mut noise = Coalescer::deserialize(
            &self
                .store
                .load_cursor(&noise_source)
                .await
                .ok()
                .flatten()
                .unwrap_or_default(),
        );
        for channel in ReliabilityLog::channels() {
            let source = channel.source();
            let after = self
                .store
                .load_cursor(&source)
                .await
                .ok()
                .flatten()
                .and_then(|cursor| cursor.parse::<u64>().ok());
            let Ok(Ok(records)) =
                tokio::task::spawn_blocking(move || channel.read_after(after)).await
            else {
                continue;
            };
            let Some(last) = records
                .iter()
                .map(|record| record.event.source_record_id)
                .max()
            else {
                continue;
            };
            let mut next_noise = noise.clone();
            let events = next_noise.admit(records, now_unix_ms());
            if self.store.record_reliability(events).await.is_ok() {
                noise = next_noise;
                let _ = self.store.save_cursor(&source, last.to_string()).await;
            }
        }
        let _ = self
            .store
            .save_cursor(&noise_source, noise.serialize())
            .await;
    }

    async fn capabilities_snapshot(&self) -> InstallsCapabilities {
        let sources = self.sources.clone();
        let mut statuses = tokio::task::spawn_blocking(move || {
            sources.iter().map(|s| s.detect()).collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();

        statuses.push(attribution_status(
            PackageSourceKind::Msi,
            self.msi.is_some(),
        ));

        let privileged = self.privileged;
        let (winget, chocolatey, scoop) = tokio::task::spawn_blocking(move || {
            let winget = attribution::installed_winget(privileged).is_some();
            let chocolatey = attribution::default_chocolatey_lib_dir().is_dir();
            let scoop = attribution::default_scoop_apps_dir()
                .map(|dir| dir.is_dir())
                .unwrap_or(false);
            (winget, chocolatey, scoop)
        })
        .await
        .unwrap_or((false, false, false));
        statuses.push(attribution_status(PackageSourceKind::Winget, winget));
        statuses.push(attribution_status(
            PackageSourceKind::Chocolatey,
            chocolatey,
        ));
        statuses.push(attribution_status(PackageSourceKind::Scoop, scoop));
        let reliability = tokio::task::spawn_blocking(|| {
            ReliabilityLog::channels()
                .iter()
                .map(|channel| channel.status())
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let reliability_available = reliability
            .iter()
            .any(|status| status.availability == SourceAvailability::Available);
        statuses.extend(reliability);

        InstallsCapabilities {
            sources: statuses,
            other_users_visible: self.privileged,
            reliability_available,
        }
    }

    async fn settings_snapshot(&self) -> InstallsSettings {
        self.ctx
            .settings
            .load_or_default::<InstallsSettings>(&settings_key(PILLAR, "settings"))
            .await
            .unwrap_or_default()
            .clamped()
    }
}

fn attribution_status(kind: PackageSourceKind, present: bool) -> SourceStatus {
    SourceStatus {
        source: kind,
        availability: if present {
            SourceAvailability::Available
        } else {
            SourceAvailability::Unavailable {
                reason: "not detected on this system".into(),
            }
        },
        live_changes: false,
    }
}

/// Runs until `stop_rx` reports a stop request: startup reconciliation, then
/// react to the registry/MSIX change signals plus a periodic safety-net
/// re-scan (also when attribution labels are refreshed).
async fn run_loop(inner: Arc<Inner>, mut stop_rx: watch::Receiver<bool>) {
    let settings = inner.settings_snapshot().await;
    *inner.settings.write() = settings.clone();

    if settings.reconcile_on_start {
        let _ = inner
            .run_cycle(
                TimestampPrecision::ApproximateAtStartup,
                PackageSourceKind::WindowsRegistry,
            )
            .await;
    }

    // Loads removals held before a restart and releases the ones now due.
    inner.release_held_removals(now_unix_ms()).await;

    let mut ticker = tokio::time::interval(RECONCILE_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let settle = Settle::default();
    let (registry, msix) = (&inner.registry_signal, &inner.msix_signal);

    loop {
        let release_at = inner
            .removals
            .next_due_in(now_unix_ms())
            .await
            .map(|wait_ms| {
                tokio::time::Instant::now()
                    + std::time::Duration::from_millis(wait_ms.unsigned_abs())
            });
        tokio::select! {
            detected_by = next_change(registry, msix) => {
                tokio::select! {
                    _ = settle.wait(move || async move { next_change(registry, msix).await; }) => {}
                    _ = stop_requested(&mut stop_rx) => break,
                }
                let _ = inner.run_cycle(TimestampPrecision::Detected, detected_by).await;
            }
            _ = sleep_until(release_at) => {
                inner.release_held_removals(now_unix_ms()).await;
            }
            _ = ticker.tick() => {
                let _ = inner
                    .run_cycle(TimestampPrecision::Detected, PackageSourceKind::WindowsRegistry)
                    .await;
            }
            _ = stop_requested(&mut stop_rx) => break,
        }
    }
}

/// The source whose change signal fires next.
async fn next_change(
    registry: &Option<Arc<Notify>>,
    msix: &Option<Arc<Notify>>,
) -> PackageSourceKind {
    tokio::select! {
        _ = wait_for(registry) => PackageSourceKind::WindowsRegistry,
        _ = wait_for(msix) => PackageSourceKind::Msix,
    }
}

/// Completes once a stop is requested (or the stop channel closes).
async fn stop_requested(stop_rx: &mut watch::Receiver<bool>) {
    loop {
        if stop_rx.changed().await.is_err() || *stop_rx.borrow() {
            return;
        }
    }
}

async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn wait_for(signal: &Option<Arc<Notify>>) {
    match signal {
        Some(notify) => notify.notified().await,
        None => std::future::pending().await,
    }
}

#[async_trait]
impl PillarBackend for Inner {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        match command {
            Command::Read(ReadCommand::Inventory { source }) => {
                let mut records = Vec::new();
                for pkg_source in &self.sources {
                    let kind = pkg_source.kind();
                    if source.as_ref().is_some_and(|filter| *filter != kind) {
                        continue;
                    }
                    records.extend(self.store.load_inventory(&kind).await?);
                }
                Ok(Response::Inventory(InventoryDiff::merge(records)))
            }
            Command::Read(ReadCommand::Events { query, source }) => {
                let events = self.store.query_events(query, source).await?;
                Ok(Response::Events(events))
            }
            Command::Read(ReadCommand::Capabilities) => {
                Ok(Response::Capabilities(self.capabilities_snapshot().await))
            }
            Command::Read(ReadCommand::Settings) => {
                Ok(Response::Settings(self.settings_snapshot().await))
            }
            Command::Read(ReadCommand::Reliability { query }) => Ok(Response::Reliability(
                self.store.query_reliability(query).await?,
            )),
            Command::Configure(ConfigureCommand::SetSettings(settings)) => {
                settings
                    .validate()
                    .map_err(|reason| RemoteError::new(ErrorCode::BadRequest, reason))?;
                self.ctx
                    .settings
                    .save_typed(&settings_key(PILLAR, "settings"), &settings)
                    .await?;
                *self.settings.write() = settings;
                Ok(Response::Ack)
            }
            Command::Configure(ConfigureCommand::Rescan) => {
                self.run_cycle(
                    TimestampPrecision::Detected,
                    PackageSourceKind::WindowsRegistry,
                )
                .await?;
                Ok(Response::Ack)
            }
        }
    }

    async fn subscribe(
        &self,
        _topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let broadcast_rx = self.events_tx.subscribe();
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(forward_events(broadcast_rx, tx));
        Ok(rx)
    }
}

/// Copies broadcast events to one subscriber. A subscriber that fell behind
/// skips what it missed and keeps going; it ends with the channel or the
/// receiver.
async fn forward_events(mut from: broadcast::Receiver<Event>, to: mpsc::Sender<Event>) {
    loop {
        let received = tokio::select! {
            received = from.recv() => received,
            () = to.closed() => break,
        };
        match received {
            Ok(event) => {
                if to.send(event).await.is_err() {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// [`Collector`] handle. A thin wrapper (rather than implementing
/// `Collector` on `Inner` directly) purely so `start()` can hand `run_loop`
/// an owned, `'static` `Arc<Inner>` - the same instance [`PillarBackend`]
/// (implemented on `Inner`, held separately as `Arc<dyn PillarBackend<..>>`
/// by [`PillarParts`]) answers commands on, since both are cloned from the
/// one `Arc<Inner>` built in [`build`].
struct WindowsInstallsCollector(Arc<Inner>);

#[async_trait]
impl Collector for WindowsInstallsCollector {
    fn name(&self) -> &str {
        "installs.windows"
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.0.ctx.privilege_mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        if self.0.started.swap(true, Ordering::SeqCst) {
            return Ok(()); // already running
        }
        let stop_rx = self.0.stop_tx.subscribe();
        let inner = self.0.clone();
        let handle = tokio::spawn(run_loop(inner, stop_rx));
        *self.0.task.lock() = Some(handle);
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        if !self.0.started.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        let _ = self.0.stop_tx.send(true);
        let handle = self.0.task.lock().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        if !self.0.started.load(Ordering::SeqCst) {
            return CollectorHealth::Unavailable {
                reason: "not started".into(),
            };
        }
        sources_health(&self.0.sources)
    }
}

/// Collector health from one probe of every source. A source degraded by
/// design ([`PackageSource::degraded_by_design`]) is unsupported, not a fault.
fn sources_health(sources: &[Arc<dyn PackageSource>]) -> CollectorHealth {
    let mut unavailable = false;
    let mut faulty = false;
    let mut limits = Vec::new();
    for source in sources {
        match source.detect().availability {
            SourceAvailability::Available => {}
            SourceAvailability::Unavailable { .. } => unavailable = true,
            SourceAvailability::Degraded { reason } => {
                if source.degraded_by_design() {
                    limits.push(format!("{:?}: {reason}", source.kind()));
                } else {
                    faulty = true;
                }
            }
        }
    }
    if unavailable {
        CollectorHealth::Degraded {
            reason: "one or more install sources unavailable".into(),
        }
    } else if faulty {
        CollectorHealth::Degraded {
            reason: "running in degraded (unprivileged) mode".into(),
        }
    } else if !limits.is_empty() {
        CollectorHealth::unsupported(limits.join("; "))
    } else {
        CollectorHealth::Healthy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::installs::{InstallEvent, InstallEventKind, PackageKey, PackageRecord};

    fn installed() -> InstallEvent {
        let source = PackageSourceKind::WindowsRegistry;
        InstallEvent {
            package: PackageRecord::new(
                PackageKey::source_name(&source, "Example"),
                "Example",
                source.clone(),
            ),
            kind: InstallEventKind::Installed,
            ts_unix_ms: 1,
            precision: TimestampPrecision::Detected,
            detected_by: source,
        }
    }

    #[tokio::test]
    async fn baseline_reaches_subscribers_as_one_event_and_skips_the_alert_sink() {
        let (events_tx, mut subscriber) = broadcast::channel(4);
        let (tx, mut alerts) = mpsc::channel(4);
        let sink = AlertSink::new(tx);

        publish_events(&events_tx, &sink, &[installed(), installed()], true).await;
        assert!(subscriber.try_recv().is_ok());
        assert!(subscriber.try_recv().is_err());
        assert!(alerts.try_recv().is_err());

        publish_events(&events_tx, &sink, &[installed()], false).await;
        assert!(subscriber.try_recv().is_ok());
        assert!(matches!(alerts.try_recv().unwrap(), AlertInput::Install(_)));
    }

    #[tokio::test]
    async fn a_burst_larger_than_the_lane_loses_nothing() {
        let (events_tx, _subscriber) = broadcast::channel(4);
        let (tx, mut alerts) = mpsc::channel(4);
        let sink = AlertSink::new(tx);
        let burst = vec![installed(); 100];
        let publish = publish_events(&events_tx, &sink, &burst, false);
        let receive = async {
            for _ in 0..burst.len() {
                assert!(alerts.recv().await.is_some());
            }
        };
        tokio::join!(publish, receive);
        assert_eq!(sink.dropped_total(), 0);
    }

    #[tokio::test]
    async fn the_forwarder_survives_a_lagged_receiver() {
        let (events_tx, from) = broadcast::channel(2);
        let (to_tx, mut to) = mpsc::channel(8);
        for _ in 0..5 {
            events_tx
                .send(Event::Install(Box::new(installed())))
                .unwrap();
        }
        let task = tokio::spawn(forward_events(from, to_tx));
        assert!(to.recv().await.is_some());
        assert!(to.recv().await.is_some());
        events_tx
            .send(Event::Install(Box::new(installed())))
            .unwrap();
        assert!(to.recv().await.is_some());
        drop(events_tx);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn forwarders_of_quiet_channels_end_with_their_subscribers() {
        let (events_tx, _) = broadcast::channel::<Event>(2);
        for _ in 0..1000 {
            let (to_tx, to) = mpsc::channel(1);
            tokio::spawn(forward_events(events_tx.subscribe(), to_tx));
            drop(to);
        }

        let metrics = tokio::runtime::Handle::current().metrics();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while metrics.num_alive_tasks() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("every forwarder ends");
    }

    struct FixedSource {
        kind: PackageSourceKind,
        availability: SourceAvailability,
        by_design: bool,
    }

    #[async_trait]
    impl PackageSource for FixedSource {
        fn kind(&self) -> PackageSourceKind {
            self.kind.clone()
        }
        fn detect(&self) -> SourceStatus {
            SourceStatus {
                source: self.kind(),
                availability: self.availability.clone(),
                live_changes: false,
            }
        }
        fn degraded_by_design(&self) -> bool {
            self.by_design
        }
        fn strategy(&self) -> crate::installs::common::ChangeStrategy {
            crate::installs::common::ChangeStrategy::Snapshot
        }
        async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
            Ok(Vec::new())
        }
    }

    fn source(
        kind: PackageSourceKind,
        availability: SourceAvailability,
        by_design: bool,
    ) -> Arc<dyn PackageSource> {
        Arc::new(FixedSource {
            kind,
            availability,
            by_design,
        })
    }

    fn degraded(reason: &str) -> SourceAvailability {
        SourceAvailability::Degraded {
            reason: reason.into(),
        }
    }

    mod held_removals {
        use super::*;
        use crate::installs::common::memory::MemoryPersistence;
        use crate::installs::common::PackageIdentity;

        const T0: UnixMs = 1_700_000_000_000;

        /// An Inno Setup style entry: stable key name, versioned DisplayName,
        /// so each version has its own `PackageKey`.
        fn app(version: &str) -> PackageRecord {
            let name = format!("Example {version}");
            let mut record = PackageRecord::new(
                PackageKey::name_publisher(&name, Some("Acme")),
                name,
                PackageSourceKind::WindowsRegistry,
            );
            record.version = Some(version.into());
            record.publisher = Some("Acme".into());
            record.extra.insert("registry_root".into(), "hklm".into());
            record
                .extra
                .insert("registry_key".into(), "Example_is1".into());
            PackageIdentity::attach(&mut record);
            record
        }

        /// The diff and commit half of `run_cycle` against one registry
        /// snapshot.
        async fn cycle(
            store: &MemoryPersistence,
            removals: &RemovalHold,
            current: Vec<PackageRecord>,
            now_ms: UnixMs,
        ) -> Vec<InstallEvent> {
            let kind = PackageSourceKind::WindowsRegistry;
            let previous = store.load_inventory(&kind).await.unwrap();
            let events = InventoryDiff::new().diff(
                &previous,
                &current,
                now_ms,
                TimestampPrecision::Detected,
                &kind,
            );
            commit_cycle(store, removals, events, vec![(kind, current)], now_ms).await
        }

        /// MSI removes the old entry before the new one is registered; the
        /// success status of the install must not stop it claiming the removal.
        #[tokio::test]
        async fn a_successful_msi_status_still_claims_the_held_removal() {
            let store = MemoryPersistence::default();
            let removals = removal_hold();
            cycle(&store, &removals, vec![app("1.0")], T0).await;
            store.events.lock().await.clear();
            assert!(cycle(&store, &removals, Vec::new(), T0 + 5_000)
                .await
                .is_empty());

            let kind = PackageSourceKind::WindowsRegistry;
            let current = vec![app("2.0")];
            let events = InventoryDiff::new().diff(
                &[],
                &current,
                T0 + 40_000,
                TimestampPrecision::Detected,
                &kind,
            );
            let status = msi_log::MsiEvent {
                event_id: 1033,
                ts_unix_ms: T0 + 40_000,
                data: ["Example 2.0", "2.0", "1033", "0", "Acme", "(NULL)"]
                    .map(String::from)
                    .to_vec(),
                product_code: None,
            };
            let events = msi_log::correlate(events, &[status], MSI_CORRELATION_WINDOW_MS);
            let back = commit_cycle(
                &store,
                &removals,
                events,
                vec![(kind, current)],
                T0 + 40_000,
            )
            .await;

            assert_eq!(back.len(), 1);
            assert_eq!(
                back[0].kind,
                InstallEventKind::Updated {
                    from_version: Some("1.0".into())
                }
            );
            assert!(removals.release_due(&store, T0 + 200_000).await.is_empty());
        }

        #[tokio::test]
        async fn an_updater_gap_becomes_one_update() {
            let store = MemoryPersistence::default();
            let removals = removal_hold();
            cycle(&store, &removals, vec![app("1.0")], T0).await;
            store.events.lock().await.clear();

            let gap = cycle(&store, &removals, Vec::new(), T0 + 5_000).await;
            assert!(gap.is_empty());
            assert!(store.events.lock().await.is_empty());
            assert!(store
                .load_inventory(&PackageSourceKind::WindowsRegistry)
                .await
                .unwrap()
                .is_empty());

            let back = cycle(&store, &removals, vec![app("2.0")], T0 + 40_000).await;
            assert_eq!(back.len(), 1);
            assert_eq!(
                back[0].kind,
                InstallEventKind::Updated {
                    from_version: Some("1.0".into())
                }
            );
            assert_eq!(*store.events.lock().await, back);
            assert!(removals.next_due_in(T0).await.is_none());
        }

        #[tokio::test]
        async fn an_unclaimed_removal_is_released_with_its_first_timestamp() {
            let store = MemoryPersistence::default();
            let removals = removal_hold();
            cycle(&store, &removals, vec![app("1.0")], T0).await;
            store.events.lock().await.clear();

            assert!(cycle(&store, &removals, Vec::new(), T0 + 5_000)
                .await
                .is_empty());
            assert!(cycle(&store, &removals, Vec::new(), T0 + 60_000)
                .await
                .is_empty());
            let released = cycle(&store, &removals, Vec::new(), T0 + 95_000).await;
            assert_eq!(released.len(), 1);
            assert_eq!(released[0].kind, InstallEventKind::Uninstalled);
            assert_eq!(released[0].ts_unix_ms, T0 + 5_000);
            assert_eq!(*store.events.lock().await, released);
        }

        #[tokio::test]
        async fn a_restart_inside_the_hold_still_pairs() {
            let store = MemoryPersistence::default();
            cycle(&store, &removal_hold(), vec![app("1.0")], T0).await;
            cycle(&store, &removal_hold(), Vec::new(), T0 + 5_000).await;
            store.events.lock().await.clear();

            let back = cycle(&store, &removal_hold(), vec![app("2.0")], T0 + 30_000).await;
            assert_eq!(back.len(), 1);
            assert!(matches!(back[0].kind, InstallEventKind::Updated { .. }));
        }

        #[tokio::test]
        async fn hidden_and_msix_removals_are_not_held() {
            let store = MemoryPersistence::default();
            let removals = removal_hold();
            let msix = PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::Msix, "App_x"),
                "App",
                PackageSourceKind::Msix,
            );
            let removed = InventoryDiff::new().diff(
                &[msix],
                &[],
                T0,
                TimestampPrecision::Detected,
                &PackageSourceKind::Msix,
            );
            let out = commit_cycle(&store, &removals, removed, Vec::new(), T0).await;
            assert_eq!(out.len(), 1);
            assert!(removals.next_due_in(T0).await.is_none());
        }
    }

    #[test]
    fn an_msix_stack_missing_by_design_reports_unsupported() {
        let health = sources_health(&[
            source(
                PackageSourceKind::WindowsRegistry,
                SourceAvailability::Available,
                false,
            ),
            source(
                PackageSourceKind::Msix,
                degraded("not in this edition"),
                true,
            ),
        ]);
        assert_eq!(
            health,
            CollectorHealth::unsupported("Msix: not in this edition")
        );
    }

    #[test]
    fn a_source_that_fails_to_read_still_reports_degraded() {
        let health = sources_health(&[
            source(
                PackageSourceKind::WindowsRegistry,
                degraded("access denied"),
                false,
            ),
            source(
                PackageSourceKind::Msix,
                degraded("not in this edition"),
                true,
            ),
        ]);
        assert!(matches!(health, CollectorHealth::Degraded { .. }));
        assert_eq!(
            sources_health(&[source(
                PackageSourceKind::WindowsRegistry,
                SourceAvailability::Available,
                false,
            )]),
            CollectorHealth::Healthy
        );
    }
}
