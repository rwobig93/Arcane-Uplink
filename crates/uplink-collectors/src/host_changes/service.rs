//! Host-changes pillar entry point. The agent calls [`build`] with a
//! [`BaselineStore`] over its database and the system-file watch settings
//! receiver.
//!
//! - [`Scanner`] - one scan round: poll every inventory source, diff against
//!   the baseline, persist, debounce and emit.
//! - [`HostChangesCollector`] - runs the scan loop and the file watcher for
//!   the collector lifecycle.
//! - [`HostChangesBackend`] - answers `Read::Inventory` from the latest scan.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::time::now_unix_ms;
use uplink_proto::error::RemoteError;
use uplink_proto::events::SystemFileWatch;
use uplink_proto::host_changes::{Command, DeviceClass, DeviceInfo, ReadCommand, Response, Topic};
use uplink_proto::query::UnixMs;

use super::common::{
    Baseline, BaselineStore, ChangeEmitter, Debouncer, FileChangeSource, InventoryDiff,
    InventorySnapshot, InventorySource, ScanWake, Shutdown, ShutdownTrigger, DEFAULT_DEBOUNCE,
};
use crate::error::PersistError;
use crate::service::{BackendContext, BuildError, PillarBackend, PillarBuildContext, PillarParts};

const COLLECTOR_NAME: &str = "host_changes";

/// Timing of the scan loop.
#[derive(Debug, Clone, Copy)]
pub struct ScanConfig {
    /// Longest wait between scans when no source asks for one.
    pub poll_interval: Duration,
    /// Least wait between scans, so a chattering source cannot spin the loop.
    pub min_gap: Duration,
    pub debounce: Duration,
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(30),
            min_gap: Duration::from_secs(1),
            debounce: DEFAULT_DEBOUNCE,
        }
    }
}

pub fn build(
    ctx: &PillarBuildContext,
    store: Arc<dyn BaselineStore>,
    system_files: watch::Receiver<SystemFileWatch>,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    let cache = Arc::new(InventoryCache::default());
    let collector = HostChangesCollector::new(
        platform_sources(),
        super::watch::source(),
        store,
        system_files,
        ChangeEmitter::new(ctx.alerts.for_source()),
        Arc::clone(&cache),
        ctx.privilege_mode,
        ScanConfig::default(),
    );
    Ok(PillarParts::new(HostChangesBackend { cache }).with_collector(Arc::new(collector)))
}

fn platform_sources() -> Vec<Arc<dyn InventorySource>> {
    #[cfg(target_os = "windows")]
    return super::windows::sources();
    #[cfg(target_os = "linux")]
    return super::linux::sources();
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    return Vec::new();
}

/// The devices seen by the latest scan of each class.
#[derive(Debug, Default)]
pub struct InventoryCache {
    devices: Mutex<BTreeMap<String, DeviceInfo>>,
}

impl InventoryCache {
    fn replace(&self, snapshot: &InventorySnapshot) {
        let mut devices = self.devices.lock();
        devices.retain(|_, device| !snapshot.classes.contains(&device.class));
        for device in &snapshot.devices {
            if snapshot.classes.contains(&device.class) {
                devices.insert(device.id.clone(), device.clone());
            }
        }
    }

    pub fn snapshot(&self) -> Vec<DeviceInfo> {
        self.devices.lock().values().cloned().collect()
    }
}

/// One scan round at a time over the sources, the baseline and the
/// debouncer.
pub struct Scanner {
    sources: Vec<Arc<dyn InventorySource>>,
    store: Arc<dyn BaselineStore>,
    emitter: ChangeEmitter,
    cache: Arc<InventoryCache>,
    baseline: Option<Baseline>,
    debouncer: Debouncer,
}

impl Scanner {
    pub fn new(
        sources: Vec<Arc<dyn InventorySource>>,
        store: Arc<dyn BaselineStore>,
        emitter: ChangeEmitter,
        cache: Arc<InventoryCache>,
        debounce: Duration,
    ) -> Self {
        Self {
            sources,
            store,
            emitter,
            cache,
            baseline: None,
            debouncer: Debouncer::new(debounce),
        }
    }

    /// Scans, records the result in the baseline and queues the changes.
    /// Nothing is queued or remembered when the store write fails, so the
    /// next round reports the same changes again.
    pub async fn scan(&mut self, now_ms: UnixMs) -> Result<(), PersistError> {
        let snapshot = self.collect().await;
        if snapshot.classes.is_empty() {
            return Ok(());
        }
        let baseline = match self.baseline.as_mut() {
            Some(baseline) => baseline,
            None => self
                .baseline
                .insert(Baseline::from_entries(self.store.load().await?)),
        };
        let result = InventoryDiff::diff(baseline, &snapshot, now_ms);
        self.store
            .commit(&result.upserts, now_ms, &result.absent)
            .await?;
        baseline.apply(&result);
        self.cache.replace(&snapshot);
        for change in result.changes {
            if let Some(immediate) = self.debouncer.push(change, now_ms) {
                self.emitter.emit(immediate);
            }
        }
        Ok(())
    }

    /// Emits the held changes that have settled.
    pub fn flush(&mut self, now_ms: UnixMs) -> usize {
        let ready = self.debouncer.drain_ready(now_ms);
        for change in &ready {
            self.emitter.emit(change.clone());
        }
        ready.len()
    }

    /// Milliseconds until a held change settles.
    pub fn next_flush_in(&self, now_ms: UnixMs) -> Option<UnixMs> {
        self.debouncer.next_ready_in(now_ms)
    }

    async fn collect(&self) -> InventorySnapshot {
        let mut classes: BTreeSet<DeviceClass> = BTreeSet::new();
        let mut devices = Vec::new();
        for source in &self.sources {
            match source.scan().await {
                Ok(found) => {
                    classes.extend(source.classes().iter().copied());
                    devices.extend(found);
                }
                Err(err) => {
                    tracing::warn!(source = source.name(), %err, "inventory scan failed");
                }
            }
        }
        InventorySnapshot { classes, devices }
    }
}

struct Running {
    handles: Vec<JoinHandle<()>>,
}

pub struct HostChangesCollector {
    sources: Vec<Arc<dyn InventorySource>>,
    files: Option<Arc<dyn FileChangeSource>>,
    store: Arc<dyn BaselineStore>,
    system_files: watch::Receiver<SystemFileWatch>,
    emitter: ChangeEmitter,
    cache: Arc<InventoryCache>,
    privilege_mode: PrivilegeMode,
    config: ScanConfig,
    shutdown: ShutdownTrigger,
    health: Arc<Mutex<CollectorHealth>>,
    running: tokio::sync::Mutex<Option<Running>>,
}

impl HostChangesCollector {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        sources: Vec<Arc<dyn InventorySource>>,
        files: Option<Arc<dyn FileChangeSource>>,
        store: Arc<dyn BaselineStore>,
        system_files: watch::Receiver<SystemFileWatch>,
        emitter: ChangeEmitter,
        cache: Arc<InventoryCache>,
        privilege_mode: PrivilegeMode,
        config: ScanConfig,
    ) -> Self {
        Self {
            sources,
            files,
            store,
            system_files,
            emitter,
            cache,
            privilege_mode,
            config,
            shutdown: ShutdownTrigger::new(),
            health: Arc::new(Mutex::new(CollectorHealth::Unavailable {
                reason: "not started".into(),
            })),
            running: tokio::sync::Mutex::new(None),
        }
    }

    /// Scans, then waits for the next scan - the poll interval, or a wake
    /// from a source - flushing settled changes as they come due without
    /// scanning again. `min_gap` separates one scan from the next.
    async fn scan_loop(
        mut scanner: Scanner,
        wake: ScanWake,
        mut shutdown: Shutdown,
        config: ScanConfig,
        health: Arc<Mutex<CollectorHealth>>,
        clock: impl Fn() -> UnixMs,
    ) {
        loop {
            let scan_started = tokio::time::Instant::now();
            let outcome = scanner.scan(clock()).await;
            scanner.flush(clock());
            *health.lock() = match outcome {
                Ok(()) => CollectorHealth::Healthy,
                Err(err) => {
                    tracing::warn!(%err, "host change baseline not saved");
                    CollectorHealth::Degraded {
                        reason: format!("baseline not saved: {err}"),
                    }
                }
            };
            tokio::select! {
                () = shutdown.wait() => return,
                () = tokio::time::sleep(config.min_gap) => {}
            }
            let next_scan = scan_started + config.poll_interval;
            loop {
                let until_scan = next_scan.saturating_duration_since(tokio::time::Instant::now());
                let wait = match scanner.next_flush_in(clock()) {
                    Some(ms) => Duration::from_millis(ms.max(0) as u64).min(until_scan),
                    None => until_scan,
                };
                tokio::select! {
                    () = shutdown.wait() => return,
                    () = wake.notified() => break,
                    () = tokio::time::sleep(wait) => {}
                }
                scanner.flush(clock());
                if tokio::time::Instant::now() >= next_scan {
                    break;
                }
            }
        }
    }
}

#[async_trait]
impl Collector for HostChangesCollector {
    fn name(&self) -> &str {
        COLLECTOR_NAME
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.privilege_mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        let mut running = self.running.lock().await;
        if running.is_some() {
            return Err(CollectorError::StartFailed {
                name: COLLECTOR_NAME.into(),
                reason: "already started".into(),
            });
        }
        self.shutdown.reset();
        let mut handles = Vec::new();
        if self.sources.is_empty() && self.files.is_none() {
            *self.health.lock() =
                CollectorHealth::unsupported("no host change sources on this platform");
        } else {
            *self.health.lock() = CollectorHealth::Starting;
        }
        if !self.sources.is_empty() {
            let wake = ScanWake::default();
            for source in &self.sources {
                source.attach(wake.clone());
            }
            let scanner = Scanner::new(
                self.sources.clone(),
                Arc::clone(&self.store),
                self.emitter.clone(),
                Arc::clone(&self.cache),
                self.config.debounce,
            );
            handles.push(tokio::spawn(Self::scan_loop(
                scanner,
                wake,
                self.shutdown.shutdown(),
                self.config,
                Arc::clone(&self.health),
                now_unix_ms,
            )));
        }
        if let Some(files) = &self.files {
            let files = Arc::clone(files);
            let settings = self.system_files.clone();
            let emitter = self.emitter.clone();
            let shutdown = self.shutdown.shutdown();
            handles.push(tokio::spawn(async move {
                files.run(settings, emitter, shutdown).await;
            }));
            if self.sources.is_empty() {
                *self.health.lock() = CollectorHealth::Healthy;
            }
        }
        *running = Some(Running { handles });
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        let Some(running) = self.running.lock().await.take() else {
            return Ok(());
        };
        self.shutdown.trigger();
        for handle in running.handles {
            if let Err(err) = handle.await {
                tracing::warn!(%err, "host change task ended abnormally");
            }
        }
        *self.health.lock() = CollectorHealth::Unavailable {
            reason: "stopped".into(),
        };
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        self.health.lock().clone()
    }
}

pub struct HostChangesBackend {
    cache: Arc<InventoryCache>,
}

impl HostChangesBackend {
    pub fn new(cache: Arc<InventoryCache>) -> Self {
        Self { cache }
    }
}

#[async_trait]
impl PillarBackend for HostChangesBackend {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        match command {
            Command::Read(ReadCommand::Inventory) => Ok(Response::Inventory(self.cache.snapshot())),
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<<Topic as uplink_proto::pillar::PillarTopic>::Event>, RemoteError>
    {
        match topic {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use uplink_proto::alerts::AlertInput;
    use uplink_proto::host_changes::HostChange;

    use super::super::common::{BaselineEntry, SourceError};
    use super::*;
    use crate::service::AlertSink;

    #[derive(Default)]
    struct MemoryBaseline {
        rows: Mutex<BTreeMap<String, BaselineEntry>>,
        failing: AtomicBool,
    }

    #[async_trait]
    impl BaselineStore for MemoryBaseline {
        async fn load(&self) -> Result<Vec<BaselineEntry>, PersistError> {
            Ok(self.rows.lock().values().cloned().collect())
        }

        async fn upsert(&self, devices: &[DeviceInfo], _seen: i64) -> Result<(), PersistError> {
            if self.failing.load(Ordering::Relaxed) {
                return Err(PersistError("down".into()));
            }
            let mut rows = self.rows.lock();
            for device in devices {
                rows.insert(
                    device.id.clone(),
                    BaselineEntry {
                        device: device.clone(),
                        present: true,
                    },
                );
            }
            Ok(())
        }

        async fn mark_absent(&self, ids: &[String]) -> Result<(), PersistError> {
            let mut rows = self.rows.lock();
            for id in ids {
                if let Some(row) = rows.get_mut(id) {
                    row.present = false;
                }
            }
            Ok(())
        }
    }

    struct FakeSource {
        devices: Mutex<Vec<DeviceInfo>>,
        fail: AtomicBool,
        scans: AtomicUsize,
    }

    impl FakeSource {
        fn new(devices: Vec<DeviceInfo>) -> Arc<Self> {
            Arc::new(Self {
                devices: Mutex::new(devices),
                fail: AtomicBool::new(false),
                scans: AtomicUsize::new(0),
            })
        }
    }

    #[async_trait]
    impl InventorySource for FakeSource {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn classes(&self) -> &'static [DeviceClass] {
            &[DeviceClass::Usb]
        }

        async fn scan(&self) -> Result<Vec<DeviceInfo>, SourceError> {
            self.scans.fetch_add(1, Ordering::Relaxed);
            if self.fail.load(Ordering::Relaxed) {
                return Err(SourceError("boom".into()));
            }
            Ok(self.devices.lock().clone())
        }
    }

    fn usb(id: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            class: DeviceClass::Usb,
            name: format!("device {id}"),
            details: None,
        }
    }

    struct Fixture {
        scanner: Scanner,
        source: Arc<FakeSource>,
        store: Arc<MemoryBaseline>,
        rx: mpsc::Receiver<AlertInput>,
    }

    fn fixture(initial: Vec<DeviceInfo>) -> Fixture {
        let (tx, rx) = mpsc::channel(16);
        let source = FakeSource::new(initial);
        let store = Arc::new(MemoryBaseline::default());
        let scanner = Scanner::new(
            vec![source.clone()],
            store.clone(),
            ChangeEmitter::new(AlertSink::new(tx)),
            Arc::new(InventoryCache::default()),
            DEFAULT_DEBOUNCE,
        );
        Fixture {
            scanner,
            source,
            store,
            rx,
        }
    }

    fn drain(rx: &mut mpsc::Receiver<AlertInput>) -> Vec<HostChange> {
        let mut out = Vec::new();
        while let Ok(AlertInput::HostChange(change)) = rx.try_recv() {
            out.push(change);
        }
        out
    }

    #[tokio::test]
    async fn the_first_scan_is_silent_and_a_later_plug_is_reported_after_the_window() {
        let mut f = fixture(vec![usb("u1")]);
        f.scanner.scan(0).await.expect("seed");
        assert_eq!(f.scanner.flush(60_000), 0);

        f.source.devices.lock().push(usb("u2"));
        f.scanner.scan(100_000).await.expect("scan");
        assert_eq!(f.scanner.flush(102_000), 0, "held inside the window");
        assert_eq!(f.scanner.flush(105_000), 1);
        assert_eq!(
            drain(&mut f.rx),
            vec![HostChange::DeviceAdded {
                device: usb("u2"),
                ts_unix_ms: 100_000
            }]
        );
    }

    #[tokio::test]
    async fn a_plug_and_unplug_inside_the_window_is_suppressed() {
        let mut f = fixture(vec![usb("u1")]);
        f.scanner.scan(0).await.expect("seed");
        f.source.devices.lock().push(usb("u2"));
        f.scanner.scan(10_000).await.expect("plug");
        f.source.devices.lock().pop();
        f.scanner.scan(12_000).await.expect("unplug");
        assert_eq!(f.scanner.flush(60_000), 0);
        assert!(drain(&mut f.rx).is_empty());
    }

    #[tokio::test]
    async fn a_failing_source_is_not_read_as_devices_leaving() {
        let mut f = fixture(vec![usb("u1")]);
        f.scanner.scan(0).await.expect("seed");
        f.source.fail.store(true, Ordering::Relaxed);
        f.scanner.scan(10_000).await.expect("skipped");
        assert_eq!(f.scanner.flush(60_000), 0);
        assert!(drain(&mut f.rx).is_empty());
    }

    #[tokio::test]
    async fn a_store_failure_keeps_the_change_for_the_next_round() {
        let mut f = fixture(vec![usb("u1")]);
        f.scanner.scan(0).await.expect("seed");
        f.source.devices.lock().push(usb("u2"));
        f.store.failing.store(true, Ordering::Relaxed);
        assert!(f.scanner.scan(10_000).await.is_err());
        f.store.failing.store(false, Ordering::Relaxed);
        f.scanner.scan(20_000).await.expect("retry");
        assert_eq!(f.scanner.flush(30_000), 1);
    }

    #[tokio::test]
    async fn the_baseline_survives_a_restart() {
        let mut f = fixture(vec![usb("u1")]);
        f.scanner.scan(0).await.expect("seed");

        let (tx, mut rx) = mpsc::channel(16);
        let mut restarted = Scanner::new(
            vec![f.source.clone()],
            f.store.clone(),
            ChangeEmitter::new(AlertSink::new(tx)),
            Arc::new(InventoryCache::default()),
            DEFAULT_DEBOUNCE,
        );
        restarted.scan(1_000).await.expect("rescan");
        assert_eq!(restarted.flush(100_000), 0, "known device is not new");
        f.source.devices.lock().clear();
        restarted.scan(2_000).await.expect("rescan");
        assert_eq!(restarted.flush(100_000), 1);
        assert!(matches!(
            drain(&mut rx).as_slice(),
            [HostChange::DeviceRemoved { .. }]
        ));
    }

    #[tokio::test]
    async fn the_backend_serves_the_latest_inventory() {
        let mut f = fixture(vec![usb("u2"), usb("u1")]);
        f.scanner.scan(0).await.expect("seed");
        let backend = HostChangesBackend::new(Arc::clone(&f.scanner.cache));
        let response = backend
            .handle(
                Command::Read(ReadCommand::Inventory),
                &BackendContext::in_process(),
            )
            .await
            .expect("inventory");
        assert_eq!(response, Response::Inventory(vec![usb("u1"), usb("u2")]));
    }

    /// Wall-clock milliseconds that follow tokio's (pausable) clock.
    fn virtual_clock() -> impl Fn() -> UnixMs {
        let origin = tokio::time::Instant::now();
        move || origin.elapsed().as_millis() as UnixMs
    }

    #[tokio::test(start_paused = true)]
    async fn a_settled_change_is_flushed_without_another_scan() {
        let mut f = fixture(vec![usb("u1")]);
        let wake = ScanWake::default();
        let trigger = ShutdownTrigger::new();
        let config = ScanConfig {
            poll_interval: Duration::from_secs(30),
            min_gap: Duration::from_secs(1),
            debounce: DEFAULT_DEBOUNCE,
        };
        let health = Arc::new(Mutex::new(CollectorHealth::Starting));
        let task = tokio::spawn(HostChangesCollector::scan_loop(
            f.scanner,
            wake.clone(),
            trigger.shutdown(),
            config,
            health,
            virtual_clock(),
        ));
        let scans = || f.source.scans.load(Ordering::Relaxed);

        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(scans(), 1);

        f.source.devices.lock().push(usb("u2"));
        wake.notify();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(scans(), 2);
        assert!(drain(&mut f.rx).is_empty(), "held inside the window");

        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(scans(), 2, "the due flush did not rescan");
        assert_eq!(drain(&mut f.rx).len(), 1);

        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(scans(), 3, "the poll interval still rescans");

        trigger.trigger();
        task.await.expect("loop ends");
    }

    #[tokio::test(start_paused = true)]
    async fn wakes_are_spaced_by_the_minimum_gap() {
        let f = fixture(vec![usb("u1")]);
        let wake = ScanWake::default();
        let trigger = ShutdownTrigger::new();
        let task = tokio::spawn(HostChangesCollector::scan_loop(
            f.scanner,
            wake.clone(),
            trigger.shutdown(),
            ScanConfig::default(),
            Arc::new(Mutex::new(CollectorHealth::Starting)),
            virtual_clock(),
        ));
        tokio::time::sleep(Duration::from_millis(10)).await;
        for _ in 0..5 {
            wake.notify();
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(f.source.scans.load(Ordering::Relaxed), 1);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(f.source.scans.load(Ordering::Relaxed), 2);
        trigger.trigger();
        task.await.expect("loop ends");
    }

    #[tokio::test]
    async fn a_failed_commit_keeps_the_previous_baseline() {
        let mut f = fixture(vec![usb("u1")]);
        f.scanner.scan(0).await.expect("seed");
        f.source.devices.lock().push(usb("u2"));
        f.store.failing.store(true, Ordering::Relaxed);
        assert!(f.scanner.scan(10_000).await.is_err());
        let rows = f.store.rows.lock();
        assert!(!rows.contains_key("u2"));
        assert!(rows["u1"].present);
    }

    #[tokio::test]
    async fn a_baseline_that_cannot_be_saved_still_reports_degraded() {
        let (_tx, system_files) = watch::channel(SystemFileWatch::default());
        let store = Arc::new(MemoryBaseline::default());
        store.failing.store(true, Ordering::Relaxed);
        let collector = HostChangesCollector::new(
            vec![FakeSource::new(vec![usb("u1")])],
            None,
            store,
            system_files,
            ChangeEmitter::new(AlertSink::disconnected()),
            Arc::new(InventoryCache::default()),
            PrivilegeMode::Privileged,
            ScanConfig::default(),
        );
        collector.start().await.expect("start");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !matches!(collector.health(), CollectorHealth::Degraded { .. }) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "still {:?}",
                collector.health()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        collector.stop().await.expect("stop");
    }

    #[tokio::test]
    async fn a_collector_without_sources_reports_unsupported() {
        let (_tx, system_files) = watch::channel(SystemFileWatch::default());
        let collector = HostChangesCollector::new(
            Vec::new(),
            None,
            Arc::new(MemoryBaseline::default()),
            system_files,
            ChangeEmitter::new(AlertSink::disconnected()),
            Arc::new(InventoryCache::default()),
            PrivilegeMode::Degraded,
            ScanConfig::default(),
        );
        collector.start().await.expect("start");
        assert_eq!(
            collector.health(),
            CollectorHealth::unsupported("no host change sources on this platform")
        );
        collector.stop().await.expect("stop");
    }
}
