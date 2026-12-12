//! Orchestration: wires the registry, MSI log, MSIX and attribution modules
//! together behind one [`PillarBackend`]/[`Collector`] pair (`Inner`
//! implements both, shared via one `Arc` - see [`build`]).
//!
//! One diff cycle ([`Inner::run_cycle`]): gather every [`PackageSource`]'s
//! current inventory, label the registry snapshot with
//! winget/Chocolatey/Scoop attribution, diff the combined snapshot against
//! the persisted one with `common::InventoryDiff` (single dedup/merge point,
//! never forked), correlate MSI log events onto the result, persist, then
//! broadcast to subscribers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};

use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc, watch, Notify};
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::time::now_unix_ms;
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::RemoteError;
use uplink_proto::installs::{
    Command, ConfigureCommand, Event, InstallsCapabilities, InstallsSettings, PackageSourceKind,
    ReadCommand, Response, SourceAvailability, SourceStatus, TimestampPrecision, Topic, PILLAR,
};

use crate::error::SourceError;
use crate::installs::common::{InstallsPersistence, InventoryDiff, PackageSource};
use crate::service::{
    settings_key, AlertSink, BackendContext, BuildError, PillarBackend, PillarBuildContext,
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
        settings: StdRwLock::new(InstallsSettings::default()),
        stop_tx,
        task: StdMutex::new(None),
        started: AtomicBool::new(false),
        baselined: AtomicBool::new(false),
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
    settings: StdRwLock<InstallsSettings>,
    stop_tx: watch::Sender<bool>,
    task: StdMutex<Option<tokio::task::JoinHandle<()>>>,
    started: AtomicBool,
    /// Set after the first cycle; that cycle diffs against an empty store and
    /// would report every installed program as new.
    baselined: AtomicBool,
}

/// Sends changes to live subscribers and, unless they are a first-run
/// baseline, to the alert engine.
fn publish_events(
    events_tx: &broadcast::Sender<Event>,
    alerts: &AlertSink,
    events: &[uplink_proto::installs::InstallEvent],
    baseline: bool,
) {
    for event in events {
        if !baseline {
            alerts.emit(AlertInput::Install(Box::new(event.clone())));
        }
        let _ = events_tx.send(Event::Install(Box::new(event.clone())));
    }
}

impl Inner {
    /// One diff cycle: see module doc.
    async fn run_cycle(
        &self,
        precision: TimestampPrecision,
        detected_by: PackageSourceKind,
    ) -> Result<Vec<uplink_proto::installs::InstallEvent>, SourceError> {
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
            let (winget, chocolatey, scoop) = tokio::task::spawn_blocking(|| {
                let winget = attribution::winget_entries();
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
            now_unix_ms(),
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

        if !events.is_empty() {
            let _ = self.store.record_events(events.clone()).await;
        }
        for (kind, records) in per_source_current {
            let _ = self.store.save_inventory(&kind, records).await;
        }
        let baseline = first_cycle && previous_all.is_empty();
        publish_events(&self.events_tx, &self.ctx.alerts, &events, baseline);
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

        let (winget, chocolatey, scoop) = tokio::task::spawn_blocking(|| {
            let winget = !attribution::winget_entries().is_empty();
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
            .load_or_default(&settings_key(PILLAR, "settings"))
            .await
            .unwrap_or_default()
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
    *inner.settings.write().expect("settings lock poisoned") = settings.clone();

    if settings.reconcile_on_start {
        let _ = inner
            .run_cycle(
                TimestampPrecision::ApproximateAtStartup,
                PackageSourceKind::WindowsRegistry,
            )
            .await;
    }

    let mut ticker = tokio::time::interval(RECONCILE_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = wait_for(&inner.registry_signal) => {
                let _ = inner
                    .run_cycle(TimestampPrecision::Detected, PackageSourceKind::WindowsRegistry)
                    .await;
            }
            _ = wait_for(&inner.msix_signal) => {
                let _ = inner
                    .run_cycle(TimestampPrecision::Detected, PackageSourceKind::Msix)
                    .await;
            }
            _ = ticker.tick() => {
                let _ = inner
                    .run_cycle(TimestampPrecision::Detected, PackageSourceKind::WindowsRegistry)
                    .await;
            }
            result = stop_rx.changed() => {
                if result.is_err() || *stop_rx.borrow() {
                    break;
                }
            }
        }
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
                self.ctx
                    .settings
                    .save_typed(&settings_key(PILLAR, "settings"), &settings)
                    .await?;
                *self.settings.write().expect("settings lock poisoned") = settings;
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
        let mut broadcast_rx = self.events_tx.subscribe();
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            while let Ok(event) = broadcast_rx.recv().await {
                if tx.send(event).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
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
        *self.0.task.lock().expect("task lock poisoned") = Some(handle);
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        if !self.0.started.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        let _ = self.0.stop_tx.send(true);
        let handle = self.0.task.lock().expect("task lock poisoned").take();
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

    #[test]
    fn baseline_reaches_subscribers_but_not_the_alert_sink() {
        let (events_tx, mut subscriber) = broadcast::channel(4);
        let (tx, mut alerts) = mpsc::channel(4);
        let sink = AlertSink::new(tx);

        publish_events(&events_tx, &sink, &[installed()], true);
        assert!(subscriber.try_recv().is_ok());
        assert!(alerts.try_recv().is_err());

        publish_events(&events_tx, &sink, &[installed()], false);
        assert!(subscriber.try_recv().is_ok());
        assert!(matches!(alerts.try_recv().unwrap(), AlertInput::Install(_)));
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
