//! Process start/stop records from `Microsoft-Windows-Kernel-Process`, so a
//! process that exits before attribution (git, curl, short-lived helpers)
//! still resolves to its own image path instead of the unknown identity.
//!
//! - [`ProcessLifecycleCache`] keeps one record per [`ProcessKey`] (pid +
//!   create time): image path, parent pid. Records are dropped
//!   [`ProcessLifecycleCache::RETAIN_AFTER_STOP`] after their stop event and
//!   the cache is capped with least-recently-used eviction.
//! - [`DevicePathMap`] turns the NT device paths ETW and
//!   `NtQuerySystemInformation` report (`\Device\HarddiskVolume3\...`) into
//!   DOS paths (`C:\...`), the form `QueryFullProcessImageNameW` returns, so
//!   both sources derive the same app identity.
//! - [`ProcessLifecycle::global`] is the one shared instance: the ETW session
//!   fills it and every `Win32ProcessInfo` lookup reads it. Without a running
//!   ETW session (unelevated, connection-table mode) it stays empty and
//!   lookups fall through to the OS.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use uplink_core::identity::ProcessKey;

/// An image path as recorded: converted to DOS form when the device prefix
/// is known, otherwise the raw NT path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImagePath {
    Dos(String),
    Device(String),
}

impl ImagePath {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Dos(path) | Self::Device(path) => path,
        }
    }

    pub fn is_dos(&self) -> bool {
        matches!(self, Self::Dos(_))
    }

    /// Final path component (`git.exe`), if any.
    pub fn file_name(&self) -> Option<&str> {
        let path = self.as_str();
        let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
        (!name.is_empty()).then_some(name)
    }
}

/// One process as reported by its start event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessRecord {
    pub key: ProcessKey,
    pub parent_pid: u32,
    pub image: ImagePath,
}

#[derive(Debug, Clone)]
struct Entry {
    record: ProcessRecord,
    stopped_at: Option<Instant>,
    last_used: u64,
}

/// Bounded `(pid, create time)` -> [`ProcessRecord`] cache.
#[derive(Debug)]
pub struct ProcessLifecycleCache {
    entries: HashMap<ProcessKey, Entry>,
    /// Create time of the newest recorded process per pid.
    latest: HashMap<u32, u64>,
    capacity: usize,
    retain_after_stop: Duration,
    clock: u64,
    last_purge: Option<Instant>,
}

impl Default for ProcessLifecycleCache {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAPACITY, Self::RETAIN_AFTER_STOP)
    }
}

impl ProcessLifecycleCache {
    pub const DEFAULT_CAPACITY: usize = 4_096;
    /// How long a record outlives its process: long enough for the pump's
    /// next live flush and the attributor's retries.
    pub const RETAIN_AFTER_STOP: Duration = Duration::from_secs(60);
    /// A stopped process still owns its pid for network events that drain
    /// after the stop event for this long.
    pub const STOP_GRACE: Duration = Duration::from_secs(5);
    const PURGE_INTERVAL: Duration = Duration::from_secs(1);

    pub fn new(capacity: usize, retain_after_stop: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            latest: HashMap::new(),
            capacity: capacity.max(1),
            retain_after_stop,
            clock: 0,
            last_purge: None,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    pub fn record_start(&mut self, record: ProcessRecord, now: Instant) {
        self.purge_if_due(now);
        let key = record.key;
        if !self.entries.contains_key(&key) && self.entries.len() >= self.capacity {
            self.purge(now);
            if self.entries.len() >= self.capacity {
                self.evict_least_recent();
            }
        }
        let last_used = self.tick();
        if self
            .latest
            .get(&key.pid)
            .is_none_or(|ticks| *ticks <= key.start_time_ticks)
        {
            self.latest.insert(key.pid, key.start_time_ticks);
        }
        self.entries.insert(
            key,
            Entry {
                record,
                stopped_at: None,
                last_used,
            },
        );
    }

    pub fn record_stop(&mut self, key: ProcessKey, now: Instant) {
        self.purge_if_due(now);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.stopped_at.get_or_insert(now);
        }
    }

    /// The record for `key`. A key without a start time (`0`) matches the
    /// newest record for its pid.
    pub fn get(&mut self, key: ProcessKey, now: Instant) -> Option<ProcessRecord> {
        self.purge_if_due(now);
        let key = if key.start_time_ticks == 0 {
            ProcessKey {
                pid: key.pid,
                start_time_ticks: *self.latest.get(&key.pid)?,
            }
        } else {
            key
        };
        let last_used = self.tick();
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = last_used;
        Some(entry.record.clone())
    }

    /// Create time of the process that currently owns `pid`, when its start
    /// was recorded and it has not been stopped for longer than
    /// [`Self::STOP_GRACE`].
    pub fn current_start(&mut self, pid: u32, now: Instant) -> Option<u64> {
        let ticks = *self.latest.get(&pid)?;
        let key = ProcessKey {
            pid,
            start_time_ticks: ticks,
        };
        let last_used = self.tick();
        let entry = self.entries.get_mut(&key)?;
        if entry
            .stopped_at
            .is_some_and(|at| now.saturating_duration_since(at) > Self::STOP_GRACE)
        {
            return None;
        }
        entry.last_used = last_used;
        Some(ticks)
    }

    /// The parent of `child`: the newest recorded process with the parent
    /// pid that started no later than the child (a newer one reused the pid).
    pub fn parent(&mut self, child: &ProcessRecord, now: Instant) -> Option<ProcessRecord> {
        let ticks = *self.latest.get(&child.parent_pid)?;
        if ticks > child.key.start_time_ticks {
            return None;
        }
        self.get(
            ProcessKey {
                pid: child.parent_pid,
                start_time_ticks: ticks,
            },
            now,
        )
    }

    fn purge_if_due(&mut self, now: Instant) {
        if self
            .last_purge
            .is_none_or(|at| now.saturating_duration_since(at) >= Self::PURGE_INTERVAL)
        {
            self.purge(now);
        }
    }

    /// Drops records whose process stopped more than `retain_after_stop` ago.
    pub fn purge(&mut self, now: Instant) {
        self.last_purge = Some(now);
        let retain = self.retain_after_stop;
        let expired: Vec<ProcessKey> = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry
                    .stopped_at
                    .is_some_and(|at| now.saturating_duration_since(at) >= retain)
            })
            .map(|(key, _)| *key)
            .collect();
        for key in expired {
            self.remove(key);
        }
    }

    /// Evicts the least recently used eighth (at least one) so a full cache
    /// does not scan on every insert.
    fn evict_least_recent(&mut self) {
        let mut by_age: Vec<(u64, ProcessKey)> = self
            .entries
            .iter()
            .map(|(key, entry)| (entry.last_used, *key))
            .collect();
        by_age.sort_unstable_by_key(|(last_used, _)| *last_used);
        let count = (self.capacity / 8).max(1);
        for (_, key) in by_age.into_iter().take(count) {
            self.remove(key);
        }
    }

    fn remove(&mut self, key: ProcessKey) {
        self.entries.remove(&key);
        if self.latest.get(&key.pid) == Some(&key.start_time_ticks) {
            self.latest.remove(&key.pid);
        }
    }
}

/// NT device prefix -> DOS drive map, e.g. `\Device\HarddiskVolume3` ->
/// `C:`.
#[derive(Debug, Clone, Default)]
pub struct DevicePathMap {
    /// Lower-case device prefix and its DOS replacement, longest first.
    prefixes: Vec<(String, String)>,
}

impl DevicePathMap {
    pub fn new(prefixes: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut prefixes: Vec<(String, String)> = prefixes
            .into_iter()
            .map(|(device, dos)| {
                (
                    device.trim_end_matches('\\').to_ascii_lowercase(),
                    dos.trim_end_matches('\\').to_string(),
                )
            })
            .filter(|(device, _)| !device.is_empty())
            .collect();
        prefixes.sort_by_key(|(device, _)| std::cmp::Reverse(device.len()));
        Self { prefixes }
    }

    /// Current drive letters (`QueryDosDeviceW`) plus `\SystemRoot`.
    pub fn load() -> Self {
        let mut prefixes = query_drive_devices();
        if let Some(root) = std::env::var_os("SystemRoot") {
            prefixes.push((
                r"\SystemRoot".to_string(),
                root.to_string_lossy().into_owned(),
            ));
        }
        Self::new(prefixes)
    }

    /// DOS form of `nt_path`; `None` when its device has no drive letter.
    pub fn to_dos(&self, nt_path: &str) -> Option<String> {
        let path = nt_path.trim();
        for prefix in [r"\??\", r"\\?\"] {
            if let Some(rest) = path.strip_prefix(prefix) {
                if is_drive_path(rest) {
                    return Some(rest.to_string());
                }
            }
        }
        if is_drive_path(path) {
            return Some(path.to_string());
        }
        if let Some(rest) = strip_prefix_ignore_case(path, r"\Device\Mup\") {
            return Some(format!(r"\\{rest}"));
        }
        self.prefixes.iter().find_map(|(device, dos)| {
            let rest = strip_prefix_ignore_case(path, device)?;
            (rest.is_empty() || rest.starts_with('\\')).then(|| format!("{dos}{rest}"))
        })
    }
}

fn is_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
}

fn strip_prefix_ignore_case<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let head = path.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &path[prefix.len()..])
}

fn query_drive_devices() -> Vec<(String, String)> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::QueryDosDeviceW;

    let mut prefixes = Vec::new();
    let mut target = vec![0u16; 1_024];
    for letter in b'A'..=b'Z' {
        let drive = format!("{}:", char::from(letter));
        let wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated and `target` is a live buffer whose
        // length the wrapper passes as the capacity.
        let len = unsafe { QueryDosDeviceW(PCWSTR(wide.as_ptr()), Some(&mut target)) } as usize;
        if len == 0 {
            continue;
        }
        // The result is a NUL-separated list; the first entry is the
        // current mapping.
        let first = target[..len.min(target.len())]
            .split(|unit| *unit == 0)
            .next()
            .unwrap_or_default();
        let device = String::from_utf16_lossy(first);
        // `subst` drives map to `\??\C:\...` and network drives to redirector
        // paths; only real volume devices are kept.
        if device.starts_with(r"\Device\") && !device.starts_with(r"\Device\LanmanRedirector") {
            prefixes.push((device, drive));
        }
    }
    prefixes
}

struct Devices {
    map: DevicePathMap,
    loaded_at: Option<Instant>,
}

/// Shared, thread-safe process lifecycle state.
pub struct ProcessLifecycle {
    cache: Mutex<ProcessLifecycleCache>,
    devices: Mutex<Devices>,
}

static GLOBAL: LazyLock<ProcessLifecycle> = LazyLock::new(ProcessLifecycle::new);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for ProcessLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessLifecycle {
    /// Minimum gap between two device map reloads triggered by unknown
    /// device prefixes (a volume mounted after the last load).
    pub const DEVICE_RELOAD_INTERVAL: Duration = Duration::from_secs(30);

    pub fn new() -> Self {
        Self {
            cache: Mutex::new(ProcessLifecycleCache::default()),
            devices: Mutex::new(Devices {
                map: DevicePathMap::default(),
                loaded_at: None,
            }),
        }
    }

    /// The instance shared by the ETW session and process lookups.
    pub fn global() -> &'static Self {
        &GLOBAL
    }

    /// Converts an NT path, reloading the drive map on a miss at most once
    /// per [`Self::DEVICE_RELOAD_INTERVAL`].
    pub fn image_path(&self, nt_path: &str, now: Instant) -> ImagePath {
        let mut devices = lock(&self.devices);
        if let Some(path) = devices.map.to_dos(nt_path) {
            return ImagePath::Dos(path);
        }
        let stale = devices
            .loaded_at
            .is_none_or(|at| now.saturating_duration_since(at) >= Self::DEVICE_RELOAD_INTERVAL);
        if stale {
            devices.map = DevicePathMap::load();
            devices.loaded_at = Some(now);
            if let Some(path) = devices.map.to_dos(nt_path) {
                return ImagePath::Dos(path);
            }
        }
        ImagePath::Device(nt_path.to_string())
    }

    pub fn on_start(&self, key: ProcessKey, parent_pid: u32, nt_image: &str, now: Instant) {
        let image = self.image_path(nt_image, now);
        lock(&self.cache).record_start(
            ProcessRecord {
                key,
                parent_pid,
                image,
            },
            now,
        );
    }

    pub fn on_stop(&self, key: ProcessKey, now: Instant) {
        lock(&self.cache).record_stop(key, now);
    }

    pub fn record(&self, key: ProcessKey, now: Instant) -> Option<ProcessRecord> {
        lock(&self.cache).get(key, now)
    }

    pub fn current_start(&self, pid: u32, now: Instant) -> Option<u64> {
        lock(&self.cache).current_start(pid, now)
    }

    pub fn parent(&self, child: &ProcessRecord, now: Instant) -> Option<ProcessRecord> {
        lock(&self.cache).parent(child, now)
    }

    pub fn len(&self) -> usize {
        lock(&self.cache).len()
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.cache).is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(pid: u32, start: u64) -> ProcessKey {
        ProcessKey {
            pid,
            start_time_ticks: start,
        }
    }

    fn record(pid: u32, start: u64, parent: u32, path: &str) -> ProcessRecord {
        ProcessRecord {
            key: key(pid, start),
            parent_pid: parent,
            image: ImagePath::Dos(path.to_string()),
        }
    }

    #[test]
    fn a_stopped_process_is_kept_for_the_retention_window() {
        let mut cache = ProcessLifecycleCache::default();
        let t0 = Instant::now();
        cache.record_start(record(10, 100, 1, r"C:\git\git.exe"), t0);
        cache.record_stop(key(10, 100), t0 + Duration::from_secs(1));

        let later = t0 + Duration::from_secs(30);
        assert_eq!(
            cache.get(key(10, 100), later).unwrap().image.as_str(),
            r"C:\git\git.exe"
        );
        let expired = t0 + Duration::from_secs(1) + ProcessLifecycleCache::RETAIN_AFTER_STOP;
        assert!(cache.get(key(10, 100), expired).is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn a_running_process_never_expires() {
        let mut cache = ProcessLifecycleCache::default();
        let t0 = Instant::now();
        cache.record_start(record(10, 100, 1, r"C:\a.exe"), t0);
        assert!(cache
            .get(key(10, 100), t0 + Duration::from_secs(3_600))
            .is_some());
    }

    #[test]
    fn the_cap_evicts_the_least_recently_used_records() {
        let mut cache = ProcessLifecycleCache::new(8, ProcessLifecycleCache::RETAIN_AFTER_STOP);
        let t0 = Instant::now();
        for pid in 1..=8 {
            cache.record_start(record(pid, 1, 0, r"C:\a.exe"), t0);
        }
        // pid 1 is used again, so pid 2 is now the oldest.
        assert!(cache.get(key(1, 1), t0).is_some());
        cache.record_start(record(9, 1, 0, r"C:\b.exe"), t0);
        assert_eq!(cache.len(), 8);
        assert!(cache.get(key(1, 1), t0).is_some());
        assert!(cache.get(key(2, 1), t0).is_none());
        assert!(cache.current_start(2, t0).is_none());
        assert!(cache.get(key(9, 1), t0).is_some());
    }

    #[test]
    fn a_full_cache_drops_expired_records_before_live_ones() {
        let mut cache = ProcessLifecycleCache::new(2, Duration::from_secs(10));
        let t0 = Instant::now();
        cache.record_start(record(1, 1, 0, r"C:\a.exe"), t0);
        cache.record_start(record(2, 1, 0, r"C:\b.exe"), t0);
        cache.record_stop(key(2, 1), t0);
        cache.record_start(record(3, 1, 0, r"C:\c.exe"), t0 + Duration::from_secs(10));
        assert!(cache.get(key(1, 1), t0).is_some());
        assert!(cache.get(key(3, 1), t0).is_some());
        assert!(cache.get(key(2, 1), t0).is_none());
    }

    #[test]
    fn current_start_follows_pid_reuse_and_the_stop_grace() {
        let mut cache = ProcessLifecycleCache::default();
        let t0 = Instant::now();
        cache.record_start(record(10, 100, 1, r"C:\old.exe"), t0);
        assert_eq!(cache.current_start(10, t0), Some(100));
        cache.record_stop(key(10, 100), t0);
        assert_eq!(
            cache.current_start(10, t0 + ProcessLifecycleCache::STOP_GRACE),
            Some(100)
        );
        assert_eq!(
            cache.current_start(10, t0 + Duration::from_secs(6)),
            None,
            "a stopped process no longer owns its pid"
        );
        cache.record_start(
            record(10, 200, 1, r"C:\new.exe"),
            t0 + Duration::from_secs(7),
        );
        assert_eq!(
            cache.current_start(10, t0 + Duration::from_secs(7)),
            Some(200)
        );
        // A key without a start time resolves to the newest process.
        assert_eq!(
            cache.get(key(10, 0), t0).unwrap().image.as_str(),
            r"C:\new.exe"
        );
        assert_eq!(cache.current_start(11, t0), None);
    }

    #[test]
    fn the_parent_must_have_started_before_the_child() {
        let mut cache = ProcessLifecycleCache::default();
        let t0 = Instant::now();
        cache.record_start(record(50, 10, 1, r"C:\ps\powershell.exe"), t0);
        let child = record(60, 20, 50, r"C:\git\git.exe");
        cache.record_start(child.clone(), t0);
        assert_eq!(
            cache.parent(&child, t0).unwrap().image.file_name(),
            Some("powershell.exe")
        );

        // The parent exited and its pid now belongs to a newer process.
        cache.record_start(record(50, 30, 1, r"C:\other.exe"), t0);
        assert!(cache.parent(&child, t0).is_none());
    }

    #[test]
    fn device_paths_convert_to_dos_paths() {
        let map = DevicePathMap::new([
            (r"\Device\HarddiskVolume3".to_string(), "C:".to_string()),
            (r"\Device\HarddiskVolume12".to_string(), "D:".to_string()),
            (r"\SystemRoot".to_string(), r"C:\Windows".to_string()),
        ]);
        assert_eq!(
            map.to_dos(r"\Device\HarddiskVolume3\Program Files\Git\cmd\git.exe")
                .as_deref(),
            Some(r"C:\Program Files\Git\cmd\git.exe")
        );
        assert_eq!(
            map.to_dos(r"\device\harddiskvolume12\tools\curl.exe")
                .as_deref(),
            Some(r"D:\tools\curl.exe"),
            "prefixes match regardless of case"
        );
        assert_eq!(
            map.to_dos(r"\Device\HarddiskVolume1\x.exe"),
            None,
            "Volume1 must not match the Volume12 or Volume3 prefix"
        );
        assert_eq!(
            map.to_dos(r"\Device\HarddiskVolume33\x.exe"),
            None,
            "a prefix only matches at a path separator"
        );
        assert_eq!(
            map.to_dos(r"\SystemRoot\System32\smss.exe").as_deref(),
            Some(r"C:\Windows\System32\smss.exe")
        );
        assert_eq!(
            map.to_dos(r"\Device\Mup\server\share\tool.exe").as_deref(),
            Some(r"\\server\share\tool.exe")
        );
        assert_eq!(
            map.to_dos(r"\??\C:\Windows\notepad.exe").as_deref(),
            Some(r"C:\Windows\notepad.exe")
        );
        assert_eq!(
            map.to_dos(r"C:\already\dos.exe").as_deref(),
            Some(r"C:\already\dos.exe")
        );
        assert_eq!(map.to_dos("Registry"), None);
    }

    #[test]
    fn image_paths_keep_unconvertible_device_paths() {
        let lifecycle = ProcessLifecycle::new();
        let now = Instant::now();
        let image = lifecycle.image_path(r"\Device\NoSuchVolume99\x.exe", now);
        assert_eq!(
            image,
            ImagePath::Device(r"\Device\NoSuchVolume99\x.exe".into())
        );
        assert_eq!(image.file_name(), Some("x.exe"));
    }

    #[test]
    fn the_system_drive_maps_to_a_volume_device() {
        let map = DevicePathMap::load();
        let root = std::env::var("SystemRoot").expect("SystemRoot is set on Windows");
        let drive = &root[..2];
        let (device, _) = query_drive_devices()
            .into_iter()
            .find(|(_, dos)| dos.eq_ignore_ascii_case(drive))
            .expect("the system drive has a device");
        let nt = format!(r"{device}\Windows\System32\cmd.exe");
        assert_eq!(
            map.to_dos(&nt).map(|path| path.to_ascii_lowercase()),
            Some(format!(r"{drive}\Windows\System32\cmd.exe").to_ascii_lowercase())
        );
    }
}
