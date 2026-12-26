//! The parallel directory walker: a dedicated thread pool lists one folder
//! per task and sends each listing to a single aggregator thread that owns
//! the [`ScanTreeBuilder`], so the tree needs no locks.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Receiver, Sender};

use super::model::{
    units_display, units_to_os, DirFlags, DirId, FileFlags, NameUnit, ScanTree, ScanTreeBuilder,
};
use super::options::{CancelToken, ScanOptions};
use super::progress::{ProgressFn, ScanProgress, ScanReport, ScanSource, Throttle};

/// What one directory entry is, as far as the walker cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawKind {
    File,
    Dir,
    /// A symlink or other name surrogate to a file; counted with 0 bytes.
    FileLink,
    /// A symlink, junction or mount point to a folder; never followed.
    DirLink {
        mount: bool,
    },
}

/// One entry of a listing; the name lives in [`RawListing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawEntry {
    name_start: u32,
    name_len: u16,
    pub kind: RawKind,
    pub alloc: u64,
    pub logical: u64,
    pub flags: FileFlags,
    /// A folder whose contents a cloud provider fetches when it is opened.
    pub recall_on_open: bool,
    /// File identity for hard-link dedupe: the 128-bit file id on Windows,
    /// `(dev << 64) | ino` on Linux for files with more than one link.
    pub identity: Option<u128>,
    /// Linux device of the entry (subvolume detection).
    pub device: Option<u64>,
}

impl RawEntry {
    pub fn file(alloc: u64, logical: u64) -> Self {
        Self {
            name_start: 0,
            name_len: 0,
            kind: RawKind::File,
            alloc,
            logical,
            flags: FileFlags::empty(),
            recall_on_open: false,
            identity: None,
            device: None,
        }
    }

    pub fn dir() -> Self {
        Self {
            kind: RawKind::Dir,
            ..Self::file(0, 0)
        }
    }

    pub fn with_kind(mut self, kind: RawKind) -> Self {
        self.kind = kind;
        self
    }
}

/// One folder's entries with their names in a single buffer.
#[derive(Debug, Default)]
pub struct RawListing {
    names: Vec<NameUnit>,
    entries: Vec<RawEntry>,
}

impl RawListing {
    pub fn push(&mut self, name: &[NameUnit], mut entry: RawEntry) {
        let len = name.len().min(usize::from(u16::MAX));
        entry.name_start = self.names.len() as u32;
        entry.name_len = len as u16;
        self.names.extend_from_slice(&name[..len]);
        self.entries.push(entry);
    }

    pub fn entries(&self) -> &[RawEntry] {
        &self.entries
    }

    pub fn name(&self, entry: &RawEntry) -> &[NameUnit] {
        let start = entry.name_start as usize;
        &self.names[start..start + usize::from(entry.name_len)]
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListError {
    Denied,
    /// The folder vanished during the scan.
    NotFound,
    Cancelled,
    Other(String),
}

/// Facts about a scan root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RootFacts {
    pub device: Option<u64>,
    /// File identities are unique on this volume (NTFS, ReFS, Linux), so
    /// hard links are counted once.
    pub dedupe_ids: bool,
}

/// Lists directories for the walker; the platform enumerators read the
/// disk, tests use a fake.
pub trait DirEnumerator: Send + Sync + 'static {
    fn open_root(&self, root: &Path) -> Result<RootFacts, ListError>;

    /// Lists `dir` into `out`. Entries pushed before an error are kept and
    /// the folder is marked partial. Checks `cancel` between batches.
    fn list(&self, dir: &Path, cancel: &AtomicBool, out: &mut RawListing) -> Result<(), ListError>;

    /// Mount points the walker must not descend in addition to the
    /// caller's list.
    fn default_mount_points(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Whether this process scans with administrator or root rights.
    fn elevated(&self) -> bool {
        false
    }

    /// Worker threads that suit the storage under `root`.
    fn suggested_threads(&self, _root: &Path) -> usize {
        4
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScanError {
    #[error("The scan was cancelled.")]
    Cancelled,
    #[error("Nothing to scan.")]
    NoRoots,
    #[error("The scan could not start: {0}")]
    Internal(String),
}

/// A finished tree with its report.
#[derive(Debug, Clone)]
pub struct ScanOutcome {
    pub tree: ScanTree,
    pub report: ScanReport,
}

const COLLAPSED: u32 = 1 << 31;
const UNMAPPED: u32 = u32::MAX;

struct Task {
    ticket: u32,
    root: u16,
    path: PathBuf,
    device: Option<u64>,
}

struct Done {
    ticket: u32,
    root: u16,
    listing: RawListing,
    /// `(entry index, child ticket, flags)` for every folder entry.
    dirs: Vec<(u32, u32, DirFlags)>,
    error: Option<ListError>,
}

struct Ctx<'a> {
    enumerator: &'a dyn DirEnumerator,
    cancel: &'a AtomicBool,
    tickets: AtomicU32,
    skip: HashSet<PathBuf>,
    pending: Vec<AtomicUsize>,
    roots_done: &'a AtomicU32,
    sender: Sender<Done>,
}

impl Ctx<'_> {
    fn finish_task(&self, root: u16, spawned: usize) {
        let pending = &self.pending[usize::from(root)];
        pending.fetch_add(spawned, Ordering::AcqRel);
        if pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.roots_done.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn run_task<'s>(scope: &rayon::Scope<'s>, ctx: &'s Ctx<'s>, task: Task) {
    if ctx.cancel.load(Ordering::Relaxed) {
        ctx.finish_task(task.root, 0);
        return;
    }
    let mut listing = RawListing::default();
    let result = ctx.enumerator.list(&task.path, ctx.cancel, &mut listing);
    if result == Err(ListError::Cancelled) {
        ctx.finish_task(task.root, 0);
        return;
    }
    let mut children = Vec::new();
    let mut dirs = Vec::new();
    for (index, entry) in listing.entries.iter().enumerate() {
        let flags = match entry.kind {
            RawKind::File | RawKind::FileLink => continue,
            RawKind::DirLink { mount: true } => DirFlags::MOUNT_SKIPPED,
            RawKind::DirLink { mount: false } => DirFlags::LINK_SKIPPED,
            RawKind::Dir => DirFlags::empty(),
        };
        let ticket = ctx.tickets.fetch_add(1, Ordering::Relaxed);
        if entry.kind != RawKind::Dir {
            dirs.push((index as u32, ticket, flags));
            continue;
        }
        let path = task.path.join(units_to_os(listing.name(entry)));
        let (flags, descend) = if ctx.skip.contains(&path) {
            (DirFlags::MOUNT_SKIPPED, false)
        } else if entry.recall_on_open {
            (DirFlags::CLOUD_SKIPPED, false)
        } else {
            match (task.device, entry.device) {
                (Some(parent), Some(child)) if parent != child => (DirFlags::SUBVOLUME, true),
                _ => (DirFlags::empty(), true),
            }
        };
        dirs.push((index as u32, ticket, flags));
        if descend {
            children.push(Task {
                ticket,
                root: task.root,
                path,
                device: entry.device.or(task.device),
            });
        }
    }
    let done = Done {
        ticket: task.ticket,
        root: task.root,
        listing,
        dirs,
        error: result.err(),
    };
    if ctx.sender.send(done).is_err() {
        ctx.finish_task(task.root, 0);
        return;
    }
    ctx.finish_task(task.root, children.len());
    for child in children {
        scope.spawn(move |scope| run_task(scope, ctx, child));
    }
}

struct Aggregator {
    builder: ScanTreeBuilder,
    map: Vec<u32>,
    dedupe: Vec<Option<HashSet<u128>>>,
    progress: ProgressFn,
    throttle: Throttle,
    state: ScanProgress,
    started: Instant,
    last_dir: DirId,
}

impl Aggregator {
    fn target(&self, ticket: u32) -> Option<(DirId, bool)> {
        let value = *self.map.get(ticket as usize)?;
        (value != UNMAPPED).then_some((DirId(value & !COLLAPSED), value & COLLAPSED != 0))
    }

    fn set(&mut self, ticket: u32, value: u32) {
        let index = ticket as usize;
        if index >= self.map.len() {
            self.map
                .resize((index + 1).max(self.map.len() * 2), UNMAPPED);
        }
        self.map[index] = value;
    }

    fn apply(&mut self, done: Done) {
        let Some((dir, collapsed)) = self.target(done.ticket) else {
            return;
        };
        self.state.dirs += 1;
        self.state.entries += done.listing.len() as u64;
        self.last_dir = dir;
        match &done.error {
            None | Some(ListError::Cancelled) => {}
            Some(ListError::NotFound) => {}
            Some(ListError::Denied) => {
                self.builder.mark(dir, DirFlags::UNREADABLE);
                self.state.unreadable += 1;
            }
            Some(ListError::Other(message)) => {
                self.builder.mark(dir, DirFlags::ERROR);
                let path = self.builder.path(dir);
                self.builder
                    .record_failure(dir, format!("{}: {message}", path.display()));
            }
        }
        if done.error.is_some() && !done.listing.is_empty() {
            self.builder.mark(dir, DirFlags::PARTIAL);
        }

        let dedupe = self
            .dedupe
            .get_mut(usize::from(done.root))
            .and_then(Option::as_mut);
        let mut seen = dedupe;
        for entry in &done.listing.entries {
            let (mut alloc, mut logical) = match entry.kind {
                RawKind::File => (entry.alloc, entry.logical),
                RawKind::FileLink => (0, 0),
                RawKind::Dir | RawKind::DirLink { .. } => continue,
            };
            let mut flags = entry.flags;
            if let (Some(identity), Some(seen)) = (entry.identity, seen.as_deref_mut()) {
                if (alloc > 0 || logical > 0) && !seen.insert(identity) {
                    alloc = 0;
                    logical = 0;
                    flags.insert(FileFlags::HARDLINKED);
                }
            }
            self.state.bytes_alloc += alloc;
            if collapsed {
                self.builder.add_dir_totals(dir, alloc, logical, 1);
            } else {
                self.builder
                    .add_file(dir, done.listing.name(entry), alloc, logical, flags);
            }
        }
        for &(index, ticket, flags) in &done.dirs {
            if collapsed || self.builder.is_full() {
                if !collapsed {
                    self.builder.mark(dir, DirFlags::PARTIAL);
                }
                self.set(ticket, dir.0 | COLLAPSED);
                continue;
            }
            let entry = &done.listing.entries[index as usize];
            let child = self.builder.add_dir(dir, done.listing.name(entry), flags);
            self.set(ticket, child.0);
        }
    }

    fn publish(&mut self, roots_done: u32, force: bool) {
        if !force && !self.throttle.due() {
            return;
        }
        self.state.elapsed = self.started.elapsed();
        self.state.roots_done = roots_done;
        self.state.current_dir = self.builder.path(self.last_dir).display().to_string();
        (self.progress)(&self.state);
    }
}

/// Walks every root with `enumerator` on the calling thread's behalf.
/// Blocking; returns when every worker has stopped.
pub fn walk(
    enumerator: &dyn DirEnumerator,
    options: &ScanOptions,
    cancel: &CancelToken,
    progress: ProgressFn,
) -> Result<ScanOutcome, ScanError> {
    if options.roots.is_empty() {
        return Err(ScanError::NoRoots);
    }
    let started = Instant::now();
    let mut builder = ScanTreeBuilder::new(options.limits());
    let mut tasks = Vec::new();
    let mut dedupe = Vec::new();
    let mut map = Vec::new();
    for (index, root) in options.roots.iter().enumerate() {
        let dir = builder.add_root(&root.path, &root.volume_id);
        map.push(dir.0);
        match enumerator.open_root(&root.path) {
            Ok(facts) => {
                dedupe.push(facts.dedupe_ids.then(HashSet::new));
                tasks.push(Task {
                    ticket: index as u32,
                    root: index as u16,
                    path: root.path.clone(),
                    device: facts.device,
                });
            }
            Err(error) => {
                dedupe.push(None);
                match error {
                    ListError::Denied => builder.mark(dir, DirFlags::UNREADABLE),
                    ListError::Other(message) => {
                        builder.mark(dir, DirFlags::ERROR);
                        builder.record_failure(dir, format!("{}: {message}", root.path.display()));
                    }
                    ListError::NotFound => {
                        builder.mark(dir, DirFlags::ERROR);
                        builder.record_failure(dir, format!("{}: not found", root.path.display()));
                    }
                    ListError::Cancelled => {}
                }
            }
        }
    }

    let threads = options
        .threads
        .unwrap_or_else(|| enumerator.suggested_threads(&options.roots[0].path))
        .clamp(1, 64);
    let skip: HashSet<PathBuf> = options
        .roots
        .iter()
        .flat_map(|root| root.mount_points_to_skip.iter().map(PathBuf::from))
        .chain(enumerator.default_mount_points())
        .collect();

    let (sender, receiver) = bounded::<Done>(256);
    let roots_done = AtomicU32::new(0);
    let ctx = Ctx {
        enumerator,
        cancel: cancel.flag(),
        tickets: AtomicU32::new(options.roots.len() as u32),
        skip,
        pending: options.roots.iter().map(|_| AtomicUsize::new(1)).collect(),
        roots_done: &roots_done,
        sender,
    };
    // Roots that could not be opened are already done.
    for (index, _) in options.roots.iter().enumerate() {
        if !tasks.iter().any(|task| usize::from(task.root) == index) {
            ctx.finish_task(index as u16, 0);
        }
    }

    let aggregator = Aggregator {
        builder,
        map,
        dedupe,
        progress,
        throttle: Throttle::new(),
        state: ScanProgress::default(),
        started,
        last_dir: DirId(0),
    };

    let pool = build_pool(threads, options.background_priority)?;
    let roots_done = &roots_done;
    let aggregator = std::thread::scope(|scope| {
        let handle = scope.spawn(move || aggregate(receiver, aggregator, roots_done));
        pool.scope(|pool_scope| {
            for task in tasks {
                let ctx = &ctx;
                pool_scope.spawn(move |pool_scope| run_task(pool_scope, ctx, task));
            }
        });
        // Dropping the only sender ends the aggregator's loop.
        drop(ctx);
        handle.join()
    })
    .map_err(|_| ScanError::Internal("the scan stopped unexpectedly".into()))?;

    let cancelled = cancel.is_cancelled();
    if cancelled && !options.keep_partial {
        return Err(ScanError::Cancelled);
    }
    let tree = aggregator.builder.finish();
    let totals = tree.totals();
    let report = ScanReport {
        source: ScanSource::Walker,
        elevated: enumerator.elevated(),
        entries: totals.files + totals.dirs,
        elapsed: started.elapsed(),
        cancelled,
        unreadable: tree.unreadable_count() as u64,
        errors: tree.failures().1,
        ..ScanReport::default()
    };
    Ok(ScanOutcome { tree, report })
}

fn aggregate(
    receiver: Receiver<Done>,
    mut aggregator: Aggregator,
    roots_done: &AtomicU32,
) -> Aggregator {
    loop {
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(done) => {
                aggregator.apply(done);
                aggregator.publish(roots_done.load(Ordering::Relaxed), false);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                aggregator.publish(roots_done.load(Ordering::Relaxed), false);
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    aggregator.publish(roots_done.load(Ordering::Relaxed), true);
    aggregator
}

fn build_pool(threads: usize, background: bool) -> Result<rayon::ThreadPool, ScanError> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|index| format!("uplink-scan-{index}"))
        .start_handler(move |_| {
            if background {
                super::lower_thread_priority();
            }
        })
        .build()
        .map_err(|error| ScanError::Internal(error.to_string()))
}

/// Runs a scan on its own thread so a cancel returns within about 50 ms
/// even while a worker is blocked in a slow system call; the workers then
/// stop on their own.
pub fn scan_detached<E: DirEnumerator>(
    enumerator: Arc<E>,
    options: ScanOptions,
    cancel: CancelToken,
    progress: ProgressFn,
) -> Result<ScanOutcome, ScanError> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let keep_partial = options.keep_partial;
    let worker_cancel = cancel.clone();
    std::thread::Builder::new()
        .name("uplink-scan".into())
        .spawn(move || {
            let _ = sender.send(walk(&*enumerator, &options, &worker_cancel, progress));
        })
        .map_err(|error| ScanError::Internal(error.to_string()))?;
    loop {
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => return result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if cancel.is_cancelled() && !keep_partial {
                    return Err(ScanError::Cancelled);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ScanError::Internal("the scan stopped unexpectedly".into()));
            }
        }
    }
}

/// An in-memory enumerator for tests and benchmarks.
#[derive(Debug, Default)]
pub struct FakeEnumerator {
    dirs: HashMap<PathBuf, Vec<(String, RawEntry)>>,
    denied: HashSet<PathBuf>,
    failing: HashMap<PathBuf, String>,
    delay: Option<Duration>,
    devices: HashMap<PathBuf, u64>,
}

impl FakeEnumerator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an entry to `dir` (and `dir` itself as listable).
    pub fn entry(&mut self, dir: impl AsRef<Path>, name: &str, entry: RawEntry) -> &mut Self {
        let dir = dir.as_ref().to_path_buf();
        if entry.kind == RawKind::Dir {
            self.dirs.entry(dir.join(name)).or_default();
        }
        self.dirs
            .entry(dir)
            .or_default()
            .push((name.to_string(), entry));
        self
    }

    pub fn deny(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.denied.insert(dir.as_ref().to_path_buf());
        self
    }

    pub fn fail(&mut self, dir: impl AsRef<Path>, message: &str) -> &mut Self {
        self.failing
            .insert(dir.as_ref().to_path_buf(), message.to_string());
        self
    }

    /// Every listing sleeps this long, checking cancel every 10 ms.
    pub fn delay(&mut self, delay: Duration) -> &mut Self {
        self.delay = Some(delay);
        self
    }

    pub fn device(&mut self, root: impl AsRef<Path>, device: u64) -> &mut Self {
        self.devices.insert(root.as_ref().to_path_buf(), device);
        self
    }

    /// Paths the walker listed are not tracked; this lists the folders the
    /// fake knows.
    pub fn known_dirs(&self) -> impl Iterator<Item = &PathBuf> {
        self.dirs.keys()
    }
}

impl DirEnumerator for FakeEnumerator {
    fn open_root(&self, root: &Path) -> Result<RootFacts, ListError> {
        if self.denied.contains(root) {
            return Err(ListError::Denied);
        }
        if !self.dirs.contains_key(root) {
            return Err(ListError::NotFound);
        }
        Ok(RootFacts {
            device: self.devices.get(root).copied(),
            dedupe_ids: true,
        })
    }

    fn list(&self, dir: &Path, cancel: &AtomicBool, out: &mut RawListing) -> Result<(), ListError> {
        if let Some(delay) = self.delay {
            let until = Instant::now() + delay;
            while Instant::now() < until {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ListError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(10).min(delay));
            }
        }
        if self.denied.contains(dir) {
            return Err(ListError::Denied);
        }
        let entries = self.dirs.get(dir).ok_or(ListError::NotFound)?;
        for (name, entry) in entries {
            out.push(&super::model::units_from_str(name), *entry);
        }
        if let Some(message) = self.failing.get(dir) {
            return Err(ListError::Other(message.clone()));
        }
        Ok(())
    }
}

/// Display text of a listing entry, for logs.
pub fn entry_display(listing: &RawListing, entry: &RawEntry) -> String {
    units_display(listing.name(entry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::model::{units_from_str, BuildLimits, ScanTreeBuilder};
    use crate::scan::options::ScanRoot;
    use crate::scan::progress::no_progress;

    fn options(root: &str) -> ScanOptions {
        ScanOptions {
            threads: Some(4),
            notable_file_min: 100,
            background_priority: false,
            ..ScanOptions::for_roots(vec![ScanRoot::new(root, "vol")])
        }
    }

    fn run(fake: FakeEnumerator, options: ScanOptions) -> ScanOutcome {
        walk(&fake, &options, &CancelToken::new(), no_progress()).unwrap()
    }

    fn p(parts: &[&str]) -> PathBuf {
        parts.iter().collect()
    }

    #[test]
    fn unreadable_folders_are_listed_and_parent_totals_stay_correct() {
        let mut fake = FakeEnumerator::new();
        fake.entry("r", "ok", RawEntry::dir())
            .entry("r", "secret", RawEntry::dir())
            .entry(p(&["r", "ok"]), "a.bin", RawEntry::file(4096, 4000))
            .entry("r", "b.txt", RawEntry::file(8192, 8000))
            .deny(p(&["r", "secret"]));
        let outcome = run(fake, options("r"));
        let tree = outcome.tree;
        let root = tree.root_ids()[0];
        assert_eq!(tree.node(root).alloc, 4096 + 8192);
        assert_eq!(tree.node(root).files, 2);
        let unreadable = tree.unreadable(10);
        assert_eq!(unreadable.len(), 1);
        assert_eq!(tree.path(unreadable[0]), p(&["r", "secret"]));
        assert_eq!(outcome.report.unreadable, 1);
        assert_eq!(outcome.report.source, ScanSource::Walker);
    }

    #[test]
    fn links_count_nothing_and_are_never_descended() {
        let mut fake = FakeEnumerator::new();
        fake.entry(
            "r",
            "junction",
            RawEntry::dir().with_kind(RawKind::DirLink { mount: false }),
        )
        .entry(
            "r",
            "mounted",
            RawEntry::dir().with_kind(RawKind::DirLink { mount: true }),
        )
        .entry(
            "r",
            "file-link",
            RawEntry::file(4096, 10).with_kind(RawKind::FileLink),
        )
        // Contents the walker must never reach.
        .entry(
            p(&["r", "junction"]),
            "huge.bin",
            RawEntry::file(1 << 30, 1 << 30),
        );
        let tree = run(fake, options("r")).tree;
        let root = tree.root_ids()[0];
        assert_eq!(tree.node(root).alloc, 0);
        assert_eq!(tree.node(root).files, 1);
        let flags: Vec<DirFlags> = tree
            .children(root)
            .into_iter()
            .map(|id| tree.node(id).flags)
            .collect();
        assert!(flags.contains(&DirFlags::LINK_SKIPPED));
        assert!(flags.contains(&DirFlags::MOUNT_SKIPPED));
    }

    #[test]
    fn recall_on_open_folders_and_listed_mounts_are_not_descended() {
        let mut fake = FakeEnumerator::new();
        let mut cloud = RawEntry::dir();
        cloud.recall_on_open = true;
        fake.entry("r", "OneDrive", cloud)
            .entry(
                p(&["r", "OneDrive"]),
                "remote.bin",
                RawEntry::file(1 << 20, 1 << 20),
            )
            .entry("r", "mnt", RawEntry::dir())
            .entry(
                p(&["r", "mnt"]),
                "other.bin",
                RawEntry::file(1 << 20, 1 << 20),
            );
        let mut options = options("r");
        options.roots[0].mount_points_to_skip = vec![p(&["r", "mnt"]).to_string_lossy().into()];
        let tree = run(fake, options).tree;
        let root = tree.root_ids()[0];
        assert_eq!(tree.node(root).alloc, 0);
        let mut flags: Vec<DirFlags> = tree
            .children(root)
            .into_iter()
            .map(|id| tree.node(id).flags)
            .collect();
        flags.sort_by_key(|f| f.bits());
        assert_eq!(flags, [DirFlags::CLOUD_SKIPPED, DirFlags::MOUNT_SKIPPED]);
    }

    #[test]
    fn hard_links_count_once_across_folders() {
        let mut fake = FakeEnumerator::new();
        let mut linked = RawEntry::file(1 << 20, 1 << 20);
        linked.identity = Some(42);
        fake.entry("r", "a", RawEntry::dir())
            .entry("r", "b", RawEntry::dir())
            .entry(p(&["r", "a"]), "one.dll", linked)
            .entry(p(&["r", "b"]), "two.dll", linked);
        let tree = run(fake, options("r")).tree;
        let root = tree.root_ids()[0];
        assert_eq!(tree.node(root).alloc, 1 << 20);
        assert_eq!(tree.node(root).files, 2);
        let linked_names = tree
            .largest_files(10, None)
            .into_iter()
            .filter(|id| tree.file(*id).flags.contains(FileFlags::HARDLINKED))
            .count();
        // The zero-byte second name is below the notable threshold.
        assert_eq!(linked_names, 0);
        assert_eq!(tree.largest_files(10, None).len(), 1);
    }

    #[test]
    fn subvolumes_are_descended_and_flagged() {
        let mut fake = FakeEnumerator::new();
        let mut sub = RawEntry::dir();
        sub.device = Some(9);
        fake.device("r", 1).entry("r", "snap", sub).entry(
            p(&["r", "snap"]),
            "data",
            RawEntry::file(4096, 4096),
        );
        let tree = run(fake, options("r")).tree;
        let root = tree.root_ids()[0];
        let child = tree.children(root)[0];
        assert_eq!(tree.node(child).flags, DirFlags::SUBVOLUME);
        assert_eq!(tree.node(root).alloc, 4096);
    }

    #[test]
    fn other_errors_keep_messages_and_partial_listings() {
        let mut fake = FakeEnumerator::new();
        fake.entry("r", "bad", RawEntry::dir())
            .entry(p(&["r", "bad"]), "x.bin", RawEntry::file(4096, 4096))
            .fail(p(&["r", "bad"]), "device error");
        let tree = run(fake, options("r")).tree;
        let root = tree.root_ids()[0];
        let bad = tree.children(root)[0];
        assert!(tree
            .node(bad)
            .flags
            .contains(DirFlags::ERROR | DirFlags::PARTIAL));
        assert_eq!(tree.node(root).alloc, 4096);
        let (failures, total) = tree.failures();
        assert_eq!(total, 1);
        assert!(failures[0].message.contains("device error"));
    }

    #[test]
    fn cancel_returns_while_folders_are_still_being_read() {
        let mut fake = FakeEnumerator::new();
        for i in 0..200 {
            fake.entry("r", &format!("d{i}"), RawEntry::dir());
        }
        // Far longer than the limit below, so waiting for one folder would fail.
        fake.delay(Duration::from_secs(60));
        let cancel = CancelToken::new();
        let canceller = cancel.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            canceller.cancel();
        });
        let result = scan_detached(Arc::new(fake), options("r"), cancel, no_progress());
        assert_eq!(result.unwrap_err(), ScanError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn cancel_can_keep_the_partial_tree() {
        let mut fake = FakeEnumerator::new();
        fake.entry("r", "d", RawEntry::dir());
        fake.delay(Duration::from_millis(300));
        let cancel = CancelToken::new();
        cancel.cancel();
        let mut options = options("r");
        options.keep_partial = true;
        let outcome = walk(&fake, &options, &cancel, no_progress()).unwrap();
        assert!(outcome.report.cancelled);
    }

    #[test]
    fn progress_reports_entries_and_the_final_state() {
        let mut fake = FakeEnumerator::new();
        fake.entry("r", "a", RawEntry::dir())
            .entry(p(&["r", "a"]), "f", RawEntry::file(10, 10));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let progress: ProgressFn = Box::new(move |state| sink.lock().unwrap().push(state.clone()));
        walk(&fake, &options("r"), &CancelToken::new(), progress).unwrap();
        let last = seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last.entries, 2);
        assert_eq!(last.dirs, 2);
        assert_eq!(last.bytes_alloc, 10);
        assert_eq!(last.roots_done, 1);
    }

    #[test]
    fn the_walker_and_direct_builder_calls_build_equal_trees() {
        let mut fake = FakeEnumerator::new();
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            notable_file_min: 100,
            ..BuildLimits::default()
        });
        let root = builder.add_root(Path::new("r"), "vol");
        let mut dirs = vec![(PathBuf::from("r"), root)];
        for i in 0..40usize {
            let (parent_path, parent) = dirs[i / 3].clone();
            let name = format!("d{i}");
            fake.entry(&parent_path, &name, RawEntry::dir());
            let id = builder.add_dir(parent, &units_from_str(&name), DirFlags::empty());
            dirs.push((parent_path.join(&name), id));
            for f in 0..5u64 {
                let size = (i as u64 * 37 + f * 101) % 900;
                let file = format!("f{f}.{}", ["a", "b", "c"][f as usize % 3]);
                fake.entry(
                    parent_path.join(&name),
                    &file,
                    RawEntry::file(size, size / 2),
                );
                builder.add_file(
                    id,
                    &units_from_str(&file),
                    size,
                    size / 2,
                    FileFlags::empty(),
                );
            }
        }
        let direct = builder.finish();
        let walked = run(fake, options("r")).tree;
        assert_eq!(walked.snapshot(), direct.snapshot());
    }

    #[test]
    fn the_folder_cap_folds_deeper_contents_into_the_last_kept_folder() {
        let mut fake = FakeEnumerator::new();
        fake.entry("r", "a", RawEntry::dir())
            .entry(p(&["r", "a"]), "b", RawEntry::dir())
            .entry(p(&["r", "a", "b"]), "c", RawEntry::dir())
            .entry(p(&["r", "a", "b", "c"]), "f", RawEntry::file(4096, 4096));
        let mut options = options("r");
        options.max_dir_nodes = 2;
        let tree = run(fake, options).tree;
        let root = tree.root_ids()[0];
        assert_eq!(tree.node(root).alloc, 4096);
        assert_eq!(tree.node(root).files, 1);
        let a = tree.children(root)[0];
        assert!(tree.node(a).flags.contains(DirFlags::PARTIAL));
    }
}
