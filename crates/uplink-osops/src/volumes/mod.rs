//! The volumes and mounts the signed-in user sees, with capacity and a
//! stable identity, listed without ever hanging on a dead network mount.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub mod mountinfo;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

pub use mountinfo::{unescape_mount_field, MountEntry};

/// How long one volume's space query may take before it is reported as not
/// responding.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Stable across reboots: Windows volume GUID path plus serial, `net:<remote>`
/// for network drives, Linux file system UUID or `dev:<major:minor>:<root>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VolumeId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Virtual,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum VolumeState {
    Ready,
    /// The space query did not answer within the probe timeout.
    NotResponding,
    Unavailable {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Volume {
    pub id: VolumeId,
    pub label: Option<String>,
    /// Every place the volume is mounted, primary (shortest) first.
    pub mount_paths: Vec<String>,
    pub fs_type: String,
    pub kind: VolumeKind,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub available_to_user_bytes: u64,
    pub is_system: bool,
    pub read_only: bool,
    pub state: VolumeState,
    /// The distinct subtrees a scanner walks for this volume.
    scan_roots: Vec<String>,
}

impl Volume {
    /// The mount paths a scan should walk, each distinct subtree once (one
    /// per btrfs subvolume, none for a bind mount of an already-listed tree).
    pub fn scan_roots(&self) -> &[String] {
        &self.scan_roots
    }

    pub fn primary_path(&self) -> Option<&str> {
        self.mount_paths.first().map(String::as_str)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeList {
    pub volumes: Vec<Volume>,
    /// Volumes without any mount path (recovery and EFI partitions), which
    /// cannot be browsed.
    pub hidden_volumes: u32,
}

/// Capacity of one volume.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Space {
    pub total: u64,
    pub free: u64,
    pub available: u64,
}

/// What a probe learned; network drives also report their file system there
/// because asking can block as long as a space query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeResult {
    pub space: Space,
    pub fs_type: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    Ready(ProbeResult),
    Failed(String),
    NotResponding,
}

type Probe = Box<dyn FnOnce() -> Result<ProbeResult, String> + Send>;

/// Lists volumes. Remembers probes still stuck on a dead mount so a later
/// call reports that mount as not responding without starting another.
#[derive(Debug, Clone, Default)]
pub struct Volumes {
    in_flight: Arc<Mutex<HashSet<String>>>,
}

impl Volumes {
    pub fn new() -> Self {
        Self::default()
    }

    /// One instance for the whole process.
    pub fn shared() -> &'static Volumes {
        static SHARED: OnceLock<Volumes> = OnceLock::new();
        SHARED.get_or_init(Volumes::new)
    }

    /// Every volume, waiting at most about `probe_timeout` in total because
    /// space queries run in parallel. Blocking.
    #[cfg(any(windows, target_os = "linux"))]
    pub fn list(&self, probe_timeout: Duration) -> VolumeList {
        #[cfg(windows)]
        return windows::list(self, probe_timeout);
        #[cfg(target_os = "linux")]
        return linux::list(self, probe_timeout);
    }

    /// Runs each `(key, probe)` on its own thread and collects the answers
    /// that arrive before `timeout`. A key whose earlier probe has not
    /// returned yet is reported `NotResponding` without starting another.
    pub fn run_probes(&self, probes: Vec<(String, Probe)>, timeout: Duration) -> Vec<ProbeOutcome> {
        let deadline = Instant::now() + timeout;
        let mut outcomes = vec![ProbeOutcome::NotResponding; probes.len()];
        let (sender, receiver) = mpsc::channel();
        let mut waiting = 0usize;
        for (index, (key, probe)) in probes.into_iter().enumerate() {
            {
                let mut in_flight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
                if !in_flight.insert(key.clone()) {
                    continue;
                }
            }
            let sender = sender.clone();
            let in_flight = Arc::clone(&self.in_flight);
            let spawned = std::thread::Builder::new()
                .name("uplink-volume-probe".into())
                .spawn(move || {
                    let result = probe();
                    in_flight
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&key);
                    let _ = sender.send((index, result));
                });
            match spawned {
                Ok(_) => waiting += 1,
                Err(error) => outcomes[index] = ProbeOutcome::Failed(error.to_string()),
            }
        }
        drop(sender);
        while waiting > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(left) {
                Ok((index, result)) => {
                    waiting -= 1;
                    outcomes[index] = match result {
                        Ok(result) => ProbeOutcome::Ready(result),
                        Err(reason) => ProbeOutcome::Failed(reason),
                    };
                }
                Err(_) => break,
            }
        }
        outcomes
    }
}

/// Applies a probe outcome to a volume.
pub(crate) fn apply_outcome(volume: &mut Volume, outcome: ProbeOutcome) {
    match outcome {
        ProbeOutcome::Ready(result) => {
            volume.total_bytes = result.space.total;
            volume.free_bytes = result.space.free;
            volume.available_to_user_bytes = result.space.available;
            if let Some(fs_type) = result.fs_type {
                volume.fs_type = fs_type;
            }
            if result.label.is_some() {
                volume.label = result.label;
            }
            volume.state = VolumeState::Ready;
        }
        ProbeOutcome::NotResponding => volume.state = VolumeState::NotResponding,
        ProbeOutcome::Failed(reason) => volume.state = VolumeState::Unavailable { reason },
    }
}

/// Orders volumes: the system volume first, then by primary path.
pub(crate) fn sort_volumes(volumes: &mut [Volume]) {
    volumes.sort_by(|a, b| {
        b.is_system.cmp(&a.is_system).then_with(|| {
            a.primary_path()
                .unwrap_or("")
                .cmp(b.primary_path().unwrap_or(""))
        })
    });
}

/// Groups Linux mounts into volumes: one per `major:minor`, real and network
/// file systems only. Pure; the OS facts arrive through `facts`.
pub fn group_mounts(entries: &[MountEntry], facts: &dyn MountFacts) -> Vec<Volume> {
    let mut groups: Vec<(String, Vec<&MountEntry>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for entry in entries
        .iter()
        .filter(|e| mountinfo::classify(&e.fs_type).is_some())
    {
        let key = format!("{}:{}", entry.major, entry.minor);
        match index.get(&key) {
            Some(&at) => groups[at].1.push(entry),
            None => {
                index.insert(key.clone(), groups.len());
                groups.push((key, vec![entry]));
            }
        }
    }

    groups
        .into_iter()
        .map(|(dev, mut mounts)| {
            mounts.sort_by(|a, b| {
                a.mount_point
                    .len()
                    .cmp(&b.mount_point.len())
                    .then_with(|| a.mount_point.cmp(&b.mount_point))
            });
            let primary = mounts[0];
            let mut mount_paths: Vec<String> = Vec::new();
            for mount in &mounts {
                if !mount_paths.contains(&mount.mount_point) {
                    mount_paths.push(mount.mount_point.clone());
                }
            }
            let kind = match mountinfo::classify(&primary.fs_type) {
                Some(mountinfo::FsClass::Network) => VolumeKind::Network,
                Some(mountinfo::FsClass::Optical) => VolumeKind::Optical,
                _ if primary.major == mountinfo::LOOP_MAJOR => VolumeKind::Virtual,
                _ if facts.is_removable(primary.major, primary.minor) => VolumeKind::Removable,
                _ => VolumeKind::Fixed,
            };
            let id = if kind == VolumeKind::Network {
                format!("net:{}", primary.source)
            } else {
                match facts.uuid(&primary.source) {
                    Some(uuid) => format!("uuid:{uuid}"),
                    None => format!("dev:{dev}:{}", primary.root),
                }
            };
            Volume {
                id: VolumeId(id),
                label: facts.label(&primary.source),
                scan_roots: scan_roots(&mounts),
                is_system: mounts.iter().any(|m| m.mount_point == "/"),
                mount_paths,
                fs_type: primary.fs_type.clone(),
                kind,
                total_bytes: 0,
                free_bytes: 0,
                available_to_user_bytes: 0,
                read_only: primary.read_only,
                state: VolumeState::NotResponding,
            }
        })
        .collect()
}

/// One mount path per distinct subtree of the file system: the shortest
/// mount of each `root`, skipping roots inside another listed root.
fn scan_roots(mounts: &[&MountEntry]) -> Vec<String> {
    let mut roots: Vec<&MountEntry> = Vec::new();
    let mut by_root: Vec<&MountEntry> = mounts.to_vec();
    by_root.sort_by(|a, b| {
        a.root
            .len()
            .cmp(&b.root.len())
            .then_with(|| a.mount_point.len().cmp(&b.mount_point.len()))
    });
    for mount in by_root {
        let inside = roots.iter().any(|kept| is_within(&mount.root, &kept.root));
        if !inside {
            roots.push(mount);
        }
    }
    let mut paths: Vec<String> = roots.into_iter().map(|m| m.mount_point.clone()).collect();
    paths.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    paths
}

/// Whether `path` is `base` or below it, by whole segments.
fn is_within(path: &str, base: &str) -> bool {
    let base = base.trim_end_matches('/');
    base.is_empty()
        || path == base
        || path
            .strip_prefix(base)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Machine facts the mount grouping needs, injectable for tests.
pub trait MountFacts {
    fn is_removable(&self, major: u32, minor: u32) -> bool;
    fn uuid(&self, source: &str) -> Option<String>;
    fn label(&self, source: &str) -> Option<String>;
}

/// Windows mapped network drives found from the logical drive mask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedDrive {
    pub letter: char,
    pub remote: Option<String>,
}

pub const DRIVE_REMOTE: u32 = 4;

/// The drive letters in `mask` whose type is remote, with their remote
/// names. Pure; the lookups are injected.
pub fn mapped_drives(
    mask: u32,
    drive_type: &dyn Fn(char) -> u32,
    remote_name: &dyn Fn(char) -> Option<String>,
) -> Vec<MappedDrive> {
    (0..26u8)
        .filter(|bit| mask & (1 << bit) != 0)
        .map(|bit| char::from(b'A' + bit))
        .filter(|&letter| drive_type(letter) == DRIVE_REMOTE)
        .map(|letter| MappedDrive {
            letter,
            remote: remote_name(letter),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_drives_come_from_the_injected_table() {
        let mask = (1 << 2) | (1 << 25) | (1 << 24);
        let drive_type = |letter: char| if letter == 'C' { 3 } else { DRIVE_REMOTE };
        let remote = |letter: char| (letter == 'Z').then(|| "\\\\nas\\media".to_string());
        let drives = mapped_drives(mask, &drive_type, &remote);
        assert_eq!(
            drives,
            [
                MappedDrive {
                    letter: 'Y',
                    remote: None
                },
                MappedDrive {
                    letter: 'Z',
                    remote: Some("\\\\nas\\media".into())
                },
            ]
        );
    }

    #[test]
    fn a_stuck_probe_times_out_and_is_not_started_twice() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let volumes = Volumes::new();
        let started = Arc::new(AtomicUsize::new(0));
        let make = |started: Arc<AtomicUsize>, sleep: Duration| -> Probe {
            Box::new(move || {
                started.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(sleep);
                Ok(ProbeResult::default())
            })
        };
        let timeout = Duration::from_secs(2);
        let begun = Instant::now();
        let outcomes = volumes.run_probes(
            vec![
                (
                    "dead".into(),
                    make(started.clone(), Duration::from_secs(60)),
                ),
                ("live".into(), make(started.clone(), Duration::ZERO)),
            ],
            timeout,
        );
        assert!(
            begun.elapsed() < Duration::from_secs(20),
            "{:?}",
            begun.elapsed()
        );
        assert_eq!(outcomes[0], ProbeOutcome::NotResponding);
        assert!(matches!(outcomes[1], ProbeOutcome::Ready(_)));

        let again = volumes.run_probes(
            vec![("dead".into(), make(started.clone(), Duration::ZERO))],
            timeout,
        );
        assert_eq!(again, [ProbeOutcome::NotResponding]);
        assert_eq!(
            started.load(Ordering::SeqCst),
            2,
            "the stuck mount must not be probed again"
        );
    }

    #[test]
    fn segment_prefixes() {
        assert!(is_within("/@home/x", "/@home"));
        assert!(!is_within("/@homes", "/@home"));
        assert!(is_within("/anything", "/"));
    }
}
