//! The notify-backed [`FileChangeSource`].

use std::collections::{BTreeMap, BTreeSet};
use std::future::pending;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use async_trait::async_trait;
use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{mpsc, watch, Notify};
use tokio::time::{interval, sleep, MissedTickBehavior};
use uplink_core::time::now_unix_ms;
use uplink_proto::events::{PathStyle, SystemFileWatch};
use uplink_proto::host_changes::FileChangeKind;
use uplink_proto::query::UnixMs;

use super::debounce::{PathDebouncer, FILE_DEBOUNCE};
use crate::host_changes::common::watch_list::{curated, WatchEntry, WatchList};
use crate::host_changes::common::{ChangeEmitter, FileChangeSource, Shutdown};

/// How often paths that could not be armed are tried again.
const REARM_INTERVAL: Duration = Duration::from_secs(30);

/// Raw backend events held between the backend thread and the loop. Past
/// this the events are dropped and the watched paths are rescanned instead.
const EVENT_QUEUE: usize = 4096;

/// Most directory entries one overflow rescan looks at.
const RESCAN_ENTRY_LIMIT: usize = 50_000;

/// What the bounded event queue could not take.
#[derive(Debug, Default)]
struct Overflow {
    dropped: AtomicU64,
    first_ms: AtomicI64,
    wake: Notify,
}

impl Overflow {
    /// Called from the backend thread for each event that did not fit.
    fn record(&self, now: UnixMs) {
        let _ = self
            .first_ms
            .compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire);
        self.dropped.fetch_add(1, Ordering::AcqRel);
        self.wake.notify_one();
    }

    /// The number of events dropped and when the first was, once per
    /// overflow; `None` when nothing was dropped since the last call.
    fn take(&self) -> Option<(u64, UnixMs)> {
        let dropped = self.dropped.swap(0, Ordering::AcqRel);
        let first = self.first_ms.swap(0, Ordering::AcqRel);
        (dropped > 0).then_some((dropped, first))
    }
}

/// Hands a backend event to the loop, or counts it as dropped when the
/// queue is full.
fn forward(events: &mpsc::Sender<Event>, overflow: &Overflow, event: Event) {
    if events.try_send(event).is_err() {
        overflow.record(now_unix_ms());
    }
}

pub struct SystemFileWatcher {
    curated: Vec<WatchEntry>,
    window: Duration,
    rearm: Duration,
}

impl SystemFileWatcher {
    /// The curated list of this OS with production timings.
    pub fn native() -> Self {
        Self::new(curated(), FILE_DEBOUNCE, REARM_INTERVAL)
    }

    pub fn new(curated: Vec<WatchEntry>, window: Duration, rearm: Duration) -> Self {
        Self {
            curated,
            window,
            rearm,
        }
    }
}

#[async_trait]
impl FileChangeSource for SystemFileWatcher {
    fn name(&self) -> &'static str {
        "system-files"
    }

    async fn run(
        &self,
        mut settings: watch::Receiver<SystemFileWatch>,
        emitter: ChangeEmitter,
        mut shutdown: Shutdown,
    ) {
        let (events_tx, mut events) = mpsc::channel::<Event>(EVENT_QUEUE);
        let overflow = Arc::new(Overflow::default());
        let backend = {
            let overflow = Arc::clone(&overflow);
            notify::recommended_watcher(move |result: notify::Result<Event>| match result {
                Ok(event) => forward(&events_tx, &overflow, event),
                Err(error) => tracing::warn!(%error, "system file watcher backend error"),
            })
        };
        let armed = match backend {
            Ok(backend) => Armed::new(backend),
            Err(error) => {
                tracing::warn!(%error, "system file watching is unavailable");
                shutdown.wait().await;
                return;
            }
        };

        let style = PathStyle::native();
        let mut list = WatchList::new(self.curated.clone(), &settings.borrow_and_update(), style);
        let Some(mut armed) = sync_blocking(armed, &list).await else {
            shutdown.wait().await;
            return;
        };
        let mut debounce = PathDebouncer::new(self.window);
        let mut rearm = interval(self.rearm);
        rearm.set_missed_tick_behavior(MissedTickBehavior::Delay);
        rearm.tick().await;
        let mut settings_open = true;

        loop {
            let ready_in = debounce
                .next_ready_in(now_unix_ms())
                .map(|ms| Duration::from_millis(ms.unsigned_abs()));
            tokio::select! {
                _ = shutdown.wait() => break,
                changed = settings.changed(), if settings_open => {
                    if changed.is_err() {
                        settings_open = false;
                        continue;
                    }
                    list = WatchList::new(
                        self.curated.clone(),
                        &settings.borrow_and_update(),
                        style,
                    );
                    armed = match sync_blocking(armed, &list).await {
                        Some(armed) => armed,
                        None => break,
                    };
                }
                Some(event) = events.recv() => accept(&list, &mut debounce, &event),
                () = overflow.wake.notified() => {
                    while let Ok(event) = events.try_recv() {
                        accept(&list, &mut debounce, &event);
                    }
                    if let Some((dropped, since)) = overflow.take() {
                        tracing::warn!(dropped, "system file events overflowed, rescanning watched paths");
                        let rescan_list = list.clone();
                        let found = tokio::task::spawn_blocking(move || rescan(&rescan_list, since))
                            .await
                            .unwrap_or_default();
                        let now = now_unix_ms();
                        for path in found {
                            debounce.push(&path, FileChangeKind::Modified, now);
                        }
                    }
                }
                _ = rearm.tick() => {
                    armed = match sync_blocking(armed, &list).await {
                        Some(armed) => armed,
                        None => break,
                    };
                }
                _ = async {
                    match ready_in {
                        Some(wait) => sleep(wait).await,
                        None => pending().await,
                    }
                } => {
                    for change in debounce.drain_ready(now_unix_ms()) {
                        emitter.emit(change);
                    }
                }
            }
        }
    }
}

fn accept(list: &WatchList, debounce: &mut PathDebouncer, event: &Event) {
    let now = now_unix_ms();
    for (path, change) in classify(event) {
        if list.accepts(&path, change) {
            debounce.push(&path, change, now);
        }
    }
}

/// [`Armed::sync`] off the async loop: it checks and registers paths with
/// blocking file system calls. `None` if the task died, which leaves nothing
/// to watch with.
async fn sync_blocking(armed: Armed, list: &WatchList) -> Option<Armed> {
    let list = list.clone();
    let synced = tokio::task::spawn_blocking(move || {
        let mut armed = armed;
        armed.sync(&list);
        armed
    })
    .await;
    match synced {
        Ok(armed) => Some(armed),
        Err(error) => {
            tracing::warn!(%error, "system file watching stopped");
            None
        }
    }
}

/// Files under the watched roots modified at or after `since_ms` that the
/// list accepts, for when events were dropped and what changed is unknown.
/// Removals cannot be seen this way. Links are not followed.
fn rescan(list: &WatchList, since_ms: UnixMs) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut budget = RESCAN_ENTRY_LIMIT;
    let mut stack: Vec<(PathBuf, bool)> = list
        .registrations()
        .wanted
        .into_iter()
        .map(|root| (root.path, root.recursive))
        .collect();
    while let Some((dir, recursive)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if budget == 0 {
                tracing::warn!("overflow rescan stopped at its entry limit");
                return found;
            }
            budget -= 1;
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                if recursive {
                    stack.push((path, true));
                }
            } else if kind.is_file()
                && modified_since(&path, since_ms)
                && list.accepts(&path, FileChangeKind::Modified)
            {
                found.push(path);
            }
        }
    }
    found
}

fn modified_since(path: &Path, since_ms: UnixMs) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|elapsed| UnixMs::try_from(elapsed.as_millis()).ok())
        .is_some_and(|modified| modified >= since_ms)
}

/// The paths a backend event touched, with what happened to each. Reads
/// (access) and unclassified events are not changes.
fn classify(event: &Event) -> Vec<(PathBuf, FileChangeKind)> {
    let change = match event.kind {
        EventKind::Create(_) => FileChangeKind::Created,
        EventKind::Remove(_) => FileChangeKind::Removed,
        EventKind::Modify(ModifyKind::Name(_)) => FileChangeKind::Renamed,
        EventKind::Modify(_) => FileChangeKind::Modified,
        EventKind::Access(_) | EventKind::Any | EventKind::Other => return Vec::new(),
    };
    event
        .paths
        .iter()
        .map(|path| (path.clone(), change))
        .collect()
}

/// The directories registered with the backend, kept in step with a
/// [`WatchList`].
struct Armed {
    backend: RecommendedWatcher,
    registered: BTreeMap<PathBuf, bool>,
    unarmed: UnarmedReports,
    refused: BTreeSet<PathBuf>,
}

impl Armed {
    fn new(backend: RecommendedWatcher) -> Self {
        Self {
            backend,
            registered: BTreeMap::new(),
            unarmed: UnarmedReports::default(),
            refused: BTreeSet::new(),
        }
    }

    /// Adds, drops and re-arms registrations so they match `list` as the
    /// file system is now. Each unwatchable or refused path is reported once
    /// until that changes. A refused path is dropped from `wanted`, so a
    /// registration made before it turned into a link is removed below.
    fn sync(&mut self, list: &WatchList) {
        let registrations = list.registrations();

        let mut refused = BTreeSet::new();
        for (path, refusal) in &registrations.refused {
            if !self.refused.contains(path) {
                tracing::warn!(path = %path.display(), %refusal, "system path refused, not watched");
            }
            refused.insert(path.clone());
        }
        self.refused = refused;

        let stale: Vec<PathBuf> = self
            .registered
            .iter()
            // `wanted` first: `exists` follows links, and a refused path must
            // not be opened again.
            .filter(|(path, recursive)| {
                !registrations
                    .wanted
                    .iter()
                    .any(|want| &want.path == *path && want.recursive == **recursive)
                    || !path.exists()
            })
            .map(|(path, _)| path.clone())
            .collect();
        for path in stale {
            let _ = self.backend.unwatch(&path);
            self.registered.remove(&path);
        }

        let mut unarmed: BTreeMap<PathBuf, Option<notify::Error>> = registrations
            .missing
            .into_iter()
            .map(|path| {
                // A path inside a closed folder looks missing.
                let denied = std::fs::metadata(&path)
                    .err()
                    .filter(|error| error.kind() == ErrorKind::PermissionDenied)
                    .map(notify::Error::io);
                (path, denied)
            })
            .collect();
        for want in registrations.wanted {
            if self.registered.contains_key(&want.path) {
                continue;
            }
            let mode = if want.recursive {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            match self.backend.watch(&want.path, mode) {
                Ok(()) => {
                    self.registered.insert(want.path, want.recursive);
                }
                Err(error) => {
                    unarmed.insert(want.path, Some(error));
                }
            }
        }

        for notice in self.unarmed.update(unarmed) {
            notice.log();
        }
    }
}

/// What to log about a path that could not be armed.
#[derive(Debug, PartialEq, Eq)]
enum Notice {
    NoPermission(PathBuf),
    Failed(PathBuf, String),
    Waiting(PathBuf),
}

impl Notice {
    fn log(&self) {
        match self {
            Notice::NoPermission(path) => tracing::warn!(
                path = %path.display(),
                "system path contents not watched: no permission to read it"
            ),
            Notice::Failed(path, error) => {
                tracing::warn!(path = %path.display(), %error, "cannot watch system path")
            }
            Notice::Waiting(path) => {
                tracing::info!(path = %path.display(), "system path not watched yet")
            }
        }
    }
}

/// The unarmed paths already reported, and whether for lack of permission, so
/// each is reported once until that changes.
#[derive(Debug, Default)]
struct UnarmedReports(BTreeMap<PathBuf, bool>);

impl UnarmedReports {
    /// Takes every path that is unarmed now, with the error of arming it if
    /// there was one, and returns what is new to report.
    fn update(&mut self, unarmed: BTreeMap<PathBuf, Option<notify::Error>>) -> Vec<Notice> {
        let mut notices = Vec::new();
        self.0.retain(|path, _| unarmed.contains_key(path));
        for (path, error) in unarmed {
            let denied = matches!(
                error.as_ref().map(|error| &error.kind),
                Some(notify::ErrorKind::Io(io)) if io.kind() == ErrorKind::PermissionDenied
            );
            if self.0.insert(path.clone(), denied) == Some(denied) {
                continue;
            }
            if denied {
                notices.push(Notice::NoPermission(path));
                continue;
            }
            if let Some(error) = error {
                notices.push(Notice::Failed(path.clone(), error.to_string()));
            }
            notices.push(Notice::Waiting(path));
        }
        notices
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tokio::sync::mpsc::Receiver;
    use tokio::time::timeout;
    use uplink_proto::alerts::AlertInput;
    use uplink_proto::host_changes::HostChange;

    use super::*;
    use crate::host_changes::common::ShutdownTrigger;
    use crate::service::AlertSink;
    use std::time::SystemTime;

    const WINDOW: Duration = Duration::from_millis(400);
    /// Ample time for the watcher to take up new paths.
    const ARM: Duration = Duration::from_millis(1_500);

    struct Harness {
        root: PathBuf,
        settings: watch::Sender<SystemFileWatch>,
        changes: Receiver<AlertInput>,
        trigger: ShutdownTrigger,
        task: tokio::task::JoinHandle<()>,
    }

    impl Harness {
        async fn start(name: &str, curated: impl FnOnce(&Path) -> Vec<WatchEntry>) -> Self {
            let root = std::env::temp_dir()
                .join(format!("uplink-file-watch-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let watcher =
                SystemFileWatcher::new(curated(&root), WINDOW, Duration::from_millis(200));
            let (settings, receiver) = watch::channel(SystemFileWatch::default());
            let (tx, changes) = mpsc::channel(256);
            let trigger = ShutdownTrigger::new();
            let emitter = ChangeEmitter::new(AlertSink::new(tx));
            let shutdown = trigger.shutdown();
            let task = tokio::spawn(async move { watcher.run(receiver, emitter, shutdown).await });
            sleep(ARM).await;
            Self {
                root,
                settings,
                changes,
                trigger,
                task,
            }
        }

        fn set(&self, extra: &[&Path], ignore: &[&Path]) {
            let text = |paths: &[&Path]| {
                paths
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect()
            };
            self.settings.send_replace(SystemFileWatch {
                extra_paths: text(extra),
                ignore_paths: text(ignore),
            });
        }

        /// The changes that follow, up to a pause. Waits long for the first one, so a busy
        /// machine only makes the test slower. Folders are left out: Windows may report one
        /// whose content changed.
        async fn next_changes(&mut self) -> Vec<(String, FileChangeKind)> {
            let mut seen = Vec::new();
            let limit = tokio::time::Instant::now() + Duration::from_secs(20);
            while seen.is_empty() && tokio::time::Instant::now() < limit {
                seen = self.changes_within(WINDOW).await;
                seen.retain(|(path, _)| !Path::new(path).is_dir());
            }
            let pause = WINDOW + Duration::from_millis(600);
            seen.extend(self.changes_within(pause).await);
            seen.retain(|(path, _)| !Path::new(path).is_dir());
            seen
        }

        /// Every change that arrives within `wait`.
        async fn changes_within(&mut self, wait: Duration) -> Vec<(String, FileChangeKind)> {
            let mut seen = Vec::new();
            let deadline = tokio::time::Instant::now() + wait;
            while let Ok(Some(input)) = timeout(
                deadline.saturating_duration_since(tokio::time::Instant::now()),
                self.changes.recv(),
            )
            .await
            {
                if let AlertInput::HostChange(HostChange::FileChanged { path, change, .. }) = input
                {
                    seen.push((path, change));
                }
            }
            seen
        }

        async fn stop(self) {
            self.trigger.trigger();
            let _ = self.task.await;
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn refused(path: &str, kind: ErrorKind) -> BTreeMap<PathBuf, Option<notify::Error>> {
        let error = notify::Error::io(std::io::Error::from(kind));
        BTreeMap::from([(PathBuf::from(path), Some(error))])
    }

    #[test]
    fn permission_denied_is_reported_once_and_not_as_not_watched_yet() {
        let mut reports = UnarmedReports::default();
        let path = PathBuf::from("closed");
        let denied = || refused("closed", ErrorKind::PermissionDenied);
        assert_eq!(
            reports.update(denied()),
            vec![Notice::NoPermission(path.clone())]
        );
        assert!(reports.update(denied()).is_empty());

        assert!(reports.update(BTreeMap::new()).is_empty());
        assert_eq!(reports.update(denied()), vec![Notice::NoPermission(path)]);
    }

    #[test]
    fn a_missing_path_or_another_error_is_reported_as_before() {
        let mut reports = UnarmedReports::default();
        let path = PathBuf::from("late");
        let missing = || BTreeMap::from([(path.clone(), None)]);
        assert_eq!(
            reports.update(missing()),
            vec![Notice::Waiting(path.clone())]
        );
        assert!(reports.update(missing()).is_empty());
        assert_eq!(
            reports.update(refused("late", ErrorKind::PermissionDenied)),
            vec![Notice::NoPermission(path.clone())],
            "a path that appears closed is reported"
        );

        let mut reports = UnarmedReports::default();
        let notices = reports.update(refused("late", ErrorKind::Other));
        assert!(
            matches!(&notices[..], [Notice::Failed(..), Notice::Waiting(_)]),
            "{notices:?}"
        );
    }

    #[tokio::test]
    async fn a_full_queue_counts_the_dropped_events_once_and_wakes_the_loop() {
        let (tx, mut rx) = mpsc::channel::<Event>(2);
        let overflow = Overflow::default();
        for _ in 0..5 {
            forward(&tx, &overflow, Event::new(EventKind::Any));
        }
        timeout(Duration::from_millis(50), overflow.wake.notified())
            .await
            .expect("the loop is woken");
        let (dropped, first) = overflow.take().expect("overflowed");
        assert_eq!(dropped, 3);
        assert!(first > 0);
        assert_eq!(overflow.take(), None, "one rescan per overflow");
        assert!(rx.try_recv().is_ok() && rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());

        forward(&tx, &overflow, Event::new(EventKind::Any));
        assert_eq!(overflow.take(), None, "a queue with room drops nothing");
    }

    #[test]
    fn a_rescan_finds_only_accepted_files_modified_since_the_overflow() {
        let root = std::env::temp_dir().join(format!("uplink-file-rescan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let old = root.join("old");
        std::fs::write(&old, "x").unwrap();
        let aged = SystemTime::now() - Duration::from_secs(3_600);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(aged)
            .unwrap();
        std::fs::write(nested.join("new"), "x").unwrap();
        std::fs::write(root.join("new"), "x").unwrap();

        let list = WatchList::new(
            vec![WatchEntry::auto(&root)],
            &SystemFileWatch::default(),
            PathStyle::native(),
        );
        let since = now_unix_ms() - 60_000;
        let mut found = rescan(&list, since);
        found.sort();
        assert_eq!(found, vec![nested.join("new"), root.join("new")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn only(seen: &[(String, FileChangeKind)], name: &str) -> FileChangeKind {
        assert_eq!(
            seen.len(),
            1,
            "expected one change for {name}, got {seen:?}"
        );
        assert!(seen[0].0.ends_with(name), "{seen:?}");
        seen[0].1
    }

    #[tokio::test]
    async fn a_listed_file_reports_create_modify_remove_and_atomic_replace() {
        let mut harness = Harness::start("lifecycle", |root| {
            vec![WatchEntry::file(root.join("listed"))]
        })
        .await;
        let listed = harness.root.join("listed");

        std::fs::write(harness.root.join("sibling"), "x").unwrap();
        std::fs::write(&listed, "one").unwrap();
        let seen = harness.next_changes().await;
        assert_eq!(only(&seen, "listed"), FileChangeKind::Created);

        std::fs::write(&listed, "two").unwrap();
        let seen = harness.next_changes().await;
        assert_eq!(only(&seen, "listed"), FileChangeKind::Modified);

        let temp = harness.root.join("listed.tmp");
        std::fs::write(&temp, "three").unwrap();
        std::fs::rename(&temp, &listed).unwrap();
        let seen = harness.next_changes().await;
        assert!(
            seen.iter().all(|(path, _)| path.ends_with("listed")),
            "{seen:?}"
        );
        assert_eq!(seen.len(), 1, "{seen:?}");

        std::fs::remove_file(&listed).unwrap();
        let seen = harness.next_changes().await;
        assert_eq!(only(&seen, "listed"), FileChangeKind::Removed);

        harness.stop().await;
    }

    #[tokio::test]
    async fn a_burst_of_writes_yields_one_change() {
        let mut harness =
            Harness::start("burst", |root| vec![WatchEntry::file(root.join("listed"))]).await;
        let listed = harness.root.join("listed");
        for step in 0..20 {
            std::fs::write(&listed, format!("write {step}")).unwrap();
        }
        let seen = harness.next_changes().await;
        assert_eq!(seen.len(), 1, "{seen:?}");
        harness.stop().await;
    }

    #[tokio::test]
    async fn an_extra_path_is_watched_after_a_settings_update() {
        let mut harness = Harness::start("extra", |_| Vec::new()).await;
        let extra = harness.root.join("extra");
        std::fs::create_dir(&extra).unwrap();
        let nested = extra.join("nested");
        std::fs::create_dir(&nested).unwrap();

        std::fs::write(extra.join("before"), "x").unwrap();
        assert!(harness
            .changes_within(WINDOW + Duration::from_millis(600))
            .await
            .is_empty());

        harness.set(&[&extra], &[]);
        sleep(ARM).await;
        std::fs::write(nested.join("after"), "x").unwrap();
        let seen = harness.next_changes().await;
        assert_eq!(only(&seen, "after"), FileChangeKind::Created);

        harness.set(&[], &[]);
        sleep(ARM).await;
        std::fs::write(nested.join("unwatched"), "x").unwrap();
        assert!(harness
            .changes_within(WINDOW + Duration::from_millis(600))
            .await
            .is_empty());
        harness.stop().await;
    }

    #[tokio::test]
    async fn an_extra_path_that_appears_later_is_picked_up() {
        let mut harness = Harness::start("late", |_| Vec::new()).await;
        let late = harness.root.join("late");
        harness.set(&[&late], &[]);
        sleep(ARM).await;

        std::fs::create_dir(&late).unwrap();
        sleep(ARM).await;
        std::fs::write(late.join("file"), "x").unwrap();
        let seen = harness.next_changes().await;
        assert_eq!(only(&seen, "file"), FileChangeKind::Created);
        harness.stop().await;
    }

    #[tokio::test]
    async fn an_ignored_path_under_an_extra_directory_emits_nothing() {
        let mut harness = Harness::start("ignore", |_| Vec::new()).await;
        let watched = harness.root.join("watched");
        std::fs::create_dir(&watched).unwrap();
        harness.set(&[&watched], &[&watched.join("skip*")]);
        sleep(ARM).await;

        std::fs::write(watched.join("skip-me"), "x").unwrap();
        std::fs::write(watched.join("keep-me"), "x").unwrap();
        let seen = harness.next_changes().await;
        assert_eq!(only(&seen, "keep-me"), FileChangeKind::Created);
        harness.stop().await;
    }

    #[tokio::test]
    async fn a_curated_directory_cannot_be_ignored() {
        let mut harness = Harness::start("curated", |root| {
            vec![WatchEntry::dir(root.join("watched"))]
        })
        .await;
        let watched = harness.root.join("watched");
        std::fs::create_dir(&watched).unwrap();
        sleep(ARM).await;
        harness.set(&[], &[&watched, &harness.root]);
        sleep(ARM).await;

        std::fs::write(watched.join("still-seen"), "x").unwrap();
        let seen = harness.next_changes().await;
        assert_eq!(only(&seen, "still-seen"), FileChangeKind::Created);
        harness.stop().await;
    }

    /// An entry the settings rules refuse is never armed, even if the
    /// settings store holds one from before the rules existed.
    #[tokio::test]
    async fn an_invalid_extra_path_is_not_watched() {
        let mut harness = Harness::start("invalid", |_| Vec::new()).await;
        let watched = harness.root.join("watched");
        std::fs::create_dir(&watched).unwrap();
        let sep = std::path::MAIN_SEPARATOR;
        let dotted = PathBuf::from(format!(
            "{}{sep}..{sep}{}",
            watched.display(),
            watched.file_name().unwrap().to_string_lossy()
        ));
        harness.set(&[&dotted], &[]);
        sleep(ARM).await;

        std::fs::write(watched.join("unseen"), "x").unwrap();
        assert!(harness
            .changes_within(WINDOW + Duration::from_millis(600))
            .await
            .is_empty());
        harness.stop().await;
    }
}
