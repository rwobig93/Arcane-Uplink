//! Per-process GPU engine time and memory from DRM fdinfo
//! (`/proc/<pid>/fdinfo/<fd>`), keyed by `drm-engine-*` and `drm-memory-*`
//! lines (i915/xe/amdgpu all use this convention). The 10 s usage tick reads
//! only processes known to hold a DRM fd, so the cost stays bounded.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use uplink_proto::query::UnixMs;

use crate::resources::common::CounterRates;

/// One fdinfo file's DRM fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DrmFdInfo {
    pub driver: Option<String>,
    /// `drm-pdev`: the device the client belongs to.
    pub pdev: Option<String>,
    /// `drm-client-id`: shared by every fd onto one DRM client.
    pub client_id: Option<String>,
    /// `drm-engine-<name>` -> nanoseconds of engine time (cumulative).
    pub engines: HashMap<String, u64>,
    /// `drm-memory-<region>` -> bytes.
    pub memory: HashMap<String, u64>,
    /// `drm-resident-<region>` -> bytes.
    pub resident: HashMap<String, u64>,
}

impl DrmFdInfo {
    /// Device-local memory this fd's client holds: `drm-memory-*` of the VRAM
    /// regions, else their `drm-resident-*`. `None` when neither is reported
    /// (for example an integrated GPU that only has system regions).
    pub fn vram_bytes(&self) -> Option<u64> {
        let vram_sum = |regions: &HashMap<String, u64>| {
            regions
                .iter()
                .filter(|(region, _)| is_vram_region(region))
                .map(|(_, bytes)| *bytes)
                .reduce(u64::saturating_add)
        };
        vram_sum(&self.memory).or_else(|| vram_sum(&self.resident))
    }
}

/// `vram*` (amdgpu, xe) and `local*` (i915 device-local memory) are on-card;
/// `gtt`, `system*` and `cpu` are host memory and not counted.
fn is_vram_region(region: &str) -> bool {
    region.starts_with("vram") || region.starts_with("local")
}

/// `1234`, `1234 B`, `12 KiB`, `3 MiB` or `1 GiB` -> bytes.
fn parse_bytes(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let amount: u64 = parts.next()?.parse().ok()?;
    let scale = match parts.next() {
        None | Some("B") => 1,
        Some("KiB") => 1 << 10,
        Some("MiB") => 1 << 20,
        Some("GiB") => 1 << 30,
        Some(_) => return None,
    };
    amount.checked_mul(scale)
}

/// Parses one `/proc/<pid>/fdinfo/<fd>` file's contents. Lines this crate
/// doesn't recognise (`pos:`, `flags:`, ...) are ignored.
pub fn parse_fdinfo(content: &str) -> DrmFdInfo {
    let mut info = DrmFdInfo::default();
    for line in content.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key == "drm-driver" {
            info.driver = Some(value.to_string());
        } else if key == "drm-pdev" {
            info.pdev = Some(value.to_string());
        } else if key == "drm-client-id" {
            info.client_id = Some(value.to_string());
        } else if let Some(engine) = key.strip_prefix("drm-engine-") {
            // Values look like `1234567890 ns`.
            if let Some(ns) = value.split_whitespace().next().and_then(|s| s.parse().ok()) {
                info.engines.insert(engine.to_string(), ns);
            }
        } else if let Some(region) = key.strip_prefix("drm-memory-") {
            if let Some(bytes) = parse_bytes(value) {
                info.memory.insert(region.to_string(), bytes);
            }
        } else if let Some(region) = key.strip_prefix("drm-resident-") {
            if let Some(bytes) = parse_bytes(value) {
                info.resident.insert(region.to_string(), bytes);
            }
        }
    }
    info
}

/// One entry per DRM client. Several fds (dup'd or inherited) can point at
/// the same client and each then reports identical totals; an fd without a
/// client id cannot be matched and stays distinct.
fn distinct_clients(fd_infos: &[DrmFdInfo]) -> Vec<&DrmFdInfo> {
    let mut seen = HashSet::new();
    fd_infos
        .iter()
        .filter(|info| info.driver.is_some())
        .filter(|info| match &info.client_id {
            Some(id) => seen.insert((info.driver.as_deref(), info.pdev.as_deref(), id.as_str())),
            None => true,
        })
        .collect()
}

/// Sums every `drm-engine-*` value across a process's distinct DRM clients.
/// A process commonly holds several clients (one per context), so totals - not
/// per-fd values - are what should feed a rate counter.
pub fn total_engine_ns(fd_infos: &[DrmFdInfo]) -> u64 {
    distinct_clients(fd_infos)
        .into_iter()
        .flat_map(|info| info.engines.values())
        .sum()
}

/// Device-local memory summed over a process's distinct DRM clients; `None`
/// when no client reports any, never a fabricated zero.
pub fn total_vram_bytes(fd_infos: &[DrmFdInfo]) -> Option<u64> {
    distinct_clients(fd_infos)
        .into_iter()
        .filter_map(DrmFdInfo::vram_bytes)
        .reduce(u64::saturating_add)
}

/// Reads every `/proc/<pid>/fdinfo/<fd>` for `pid`, returning the DRM ones
/// (non-DRM fds - sockets, regular files - parse to an all-`None`/empty
/// [`DrmFdInfo`] and are filtered out here).
pub fn read_process_fdinfo(proc_root: &Path, pid: u32) -> Vec<DrmFdInfo> {
    let dir = proc_root.join(pid.to_string()).join("fdinfo");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .map(|content| parse_fdinfo(&content))
        .filter(|info| info.driver.is_some())
        .collect()
}

/// Engine busy percent of one adapter's time for an engine-ns-per-second rate.
pub fn engine_pct(ns_per_sec: f64) -> f64 {
    (ns_per_sec / 1_000_000_000.0 * 100.0).clamp(0.0, 100.0)
}

/// One process's GPU reading from a usage tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcessDrmUsage {
    /// `None` on the first observation of the process.
    pub gpu_pct: Option<f64>,
    pub memory_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct Scanned {
    holds_drm: bool,
    at_tick: u64,
}

/// Per-process DRM usage across usage ticks. Which processes hold a DRM fd is
/// remembered, so a process without one is not re-read on every tick.
#[derive(Debug)]
pub struct DrmUsage {
    proc_root: PathBuf,
    tick: u64,
    scanned: HashMap<(u32, u64), Scanned>,
    engine_rates: CounterRates<(u32, u64)>,
}

impl DrmUsage {
    /// A process that held no DRM fd is looked at again after this many ticks
    /// (staggered by pid) in case it opened one since.
    const RESCAN_TICKS: u64 = 30;

    pub fn new(proc_root: PathBuf) -> Self {
        Self {
            proc_root,
            tick: 0,
            scanned: HashMap::new(),
            engine_rates: CounterRates::new(),
        }
    }

    fn rescan_due(&self, pid: u32, scanned: Scanned) -> bool {
        !scanned.holds_drm
            && self.tick.saturating_sub(scanned.at_tick)
                >= Self::RESCAN_TICKS + u64::from(pid) % Self::RESCAN_TICKS
    }

    /// GPU usage of every process holding a DRM fd. `processes` is each live
    /// process as `(pid, start_time_ticks)`.
    pub fn sample(
        &mut self,
        processes: impl IntoIterator<Item = (u32, u64)>,
        ts: UnixMs,
    ) -> HashMap<u32, ProcessDrmUsage> {
        self.tick += 1;
        let mut usage = HashMap::new();
        let mut live = HashSet::new();
        for (pid, start) in processes {
            let key = (pid, start);
            live.insert(key);
            let previous = self.scanned.get(&key).copied();
            if previous.is_some_and(|known| !known.holds_drm && !self.rescan_due(pid, known)) {
                continue;
            }
            let fd_infos = read_process_fdinfo(&self.proc_root, pid);
            let holds_drm = !fd_infos.is_empty();
            self.scanned.insert(
                key,
                Scanned {
                    holds_drm,
                    at_tick: self.tick,
                },
            );
            if !holds_drm {
                self.engine_rates.retain(|k| *k != key);
                continue;
            }
            let gpu_pct = self
                .engine_rates
                .update(key, total_engine_ns(&fd_infos), ts)
                .map(engine_pct);
            usage.insert(
                pid,
                ProcessDrmUsage {
                    gpu_pct,
                    memory_bytes: total_vram_bytes(&fd_infos),
                },
            );
        }
        self.scanned.retain(|key, _| live.contains(key));
        self.engine_rates.retain(|key| live.contains(key));
        usage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_amdgpu_fdinfo_fixture() {
        let fixture = include_str!("../../../tests/fixtures/resources/fdinfo_amdgpu");
        let info = parse_fdinfo(fixture);
        assert_eq!(info.driver.as_deref(), Some("amdgpu"));
        assert_eq!(info.engines.get("gfx"), Some(&1_234_567_890));
        assert_eq!(info.engines.get("compute"), Some(&0));
    }

    #[test]
    fn parses_i915_fdinfo_fixture() {
        let fixture = include_str!("../../../tests/fixtures/resources/fdinfo_i915");
        let info = parse_fdinfo(fixture);
        assert_eq!(info.driver.as_deref(), Some("i915"));
        assert_eq!(info.engines.get("render"), Some(&42));
    }

    #[test]
    fn non_drm_fdinfo_has_no_driver() {
        let info = parse_fdinfo("pos:\t0\nflags:\t02100002\nmnt_id:\t25\nino:\t47\n");
        assert_eq!(info.driver, None);
        assert!(info.engines.is_empty());
    }

    #[test]
    fn sums_engine_time_across_fds_ignoring_non_drm() {
        let drm_a = parse_fdinfo(include_str!(
            "../../../tests/fixtures/resources/fdinfo_amdgpu"
        ));
        let non_drm = parse_fdinfo("pos:\t0\n");
        assert_eq!(total_engine_ns(&[drm_a, non_drm]), 1_234_567_890);
    }

    #[test]
    fn missing_process_yields_no_fdinfo() {
        assert!(read_process_fdinfo(Path::new("/does/not/exist/uplink-fdinfo-test"), 1).is_empty());
    }

    fn amdgpu_fd(client: &str, vram_kib: u64, engine_ns: u64) -> String {
        format!(
            "pos:\t0\ndrm-driver:\tamdgpu\ndrm-pdev:\t0000:03:00.0\ndrm-client-id:\t{client}\n\
             drm-engine-gfx:\t{engine_ns} ns\ndrm-memory-vram:\t{vram_kib} KiB\ndrm-memory-gtt:\t4096 KiB\n"
        )
    }

    #[test]
    fn memory_units_convert_to_bytes_and_system_regions_are_excluded() {
        let info = parse_fdinfo(include_str!(
            "../../../tests/fixtures/resources/fdinfo_amdgpu"
        ));
        assert_eq!(info.memory.get("vram"), Some(&(123_456 * 1024)));
        assert_eq!(info.vram_bytes(), Some(123_456 * 1024));
        assert_eq!(parse_bytes("7"), Some(7));
        assert_eq!(parse_bytes("2 MiB"), Some(2 << 20));
        assert_eq!(parse_bytes("2 parsecs"), None);
    }

    #[test]
    fn integrated_driver_without_device_memory_reports_none_not_zero() {
        let info = parse_fdinfo(include_str!(
            "../../../tests/fixtures/resources/fdinfo_i915"
        ));
        assert_eq!(info.vram_bytes(), None);
        let system_only =
            parse_fdinfo("drm-driver:\ti915\ndrm-client-id:\t3\ndrm-memory-system0:\t64 KiB\n");
        assert_eq!(system_only.vram_bytes(), None);
        let local =
            parse_fdinfo("drm-driver:\ti915\ndrm-client-id:\t3\ndrm-memory-local0:\t64 KiB\n");
        assert_eq!(local.vram_bytes(), Some(64 * 1024));
    }

    #[test]
    fn resident_memory_is_the_fallback_when_memory_is_absent() {
        let resident_only = parse_fdinfo(
            "drm-driver:\tamdgpu\ndrm-client-id:\t1\ndrm-resident-vram:\t8 KiB\ndrm-resident-gtt:\t1 KiB\n",
        );
        assert_eq!(resident_only.vram_bytes(), Some(8 * 1024));
        let both = parse_fdinfo(
            "drm-driver:\tamdgpu\ndrm-client-id:\t1\ndrm-memory-vram:\t16 KiB\ndrm-resident-vram:\t8 KiB\n",
        );
        assert_eq!(both.vram_bytes(), Some(16 * 1024));
    }

    #[test]
    fn fds_of_one_client_count_once_and_distinct_clients_sum() {
        let a = parse_fdinfo(&amdgpu_fd("10", 100, 5));
        let a_dup = parse_fdinfo(&amdgpu_fd("10", 100, 5));
        let b = parse_fdinfo(&amdgpu_fd("11", 50, 7));
        assert_eq!(
            total_vram_bytes(&[a.clone(), a_dup.clone()]),
            Some(100 * 1024)
        );
        assert_eq!(total_engine_ns(&[a.clone(), a_dup.clone()]), 5);
        assert_eq!(total_vram_bytes(&[a, a_dup, b.clone()]), Some(150 * 1024));
        assert_eq!(total_engine_ns(&[b]), 7);
        let no_memory = parse_fdinfo("drm-driver:\ti915\ndrm-client-id:\t3\n");
        assert_eq!(total_vram_bytes(&[no_memory]), None);
    }

    struct ProcTree(PathBuf);

    impl ProcTree {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("uplink-drm-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            Self(root)
        }

        fn write(&self, pid: u32, fd: u32, body: &str) {
            let dir = self.0.join(pid.to_string()).join("fdinfo");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(fd.to_string()), body).unwrap();
        }
    }

    impl Drop for ProcTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn engine_deltas_become_percent_of_wall_time_and_first_sight_is_none() {
        let tree = ProcTree::new("pct");
        let mut usage = DrmUsage::new(tree.0.clone());
        tree.write(5, 3, &amdgpu_fd("10", 100, 1_000_000_000));
        tree.write(
            6,
            4,
            "drm-driver:\ti915\ndrm-client-id:\t3\ndrm-engine-render:\t0 ns\n",
        );
        let procs = [(5, 1), (6, 1)];

        let first = usage.sample(procs, 0);
        assert_eq!(first[&5].gpu_pct, None);
        assert_eq!(first[&5].memory_bytes, Some(100 * 1024));
        assert_eq!(first[&6].gpu_pct, None);
        assert_eq!(first[&6].memory_bytes, None);

        tree.write(5, 3, &amdgpu_fd("10", 100, 6_000_000_000));
        tree.write(
            6,
            4,
            "drm-driver:\ti915\ndrm-client-id:\t3\ndrm-engine-render:\t3000000000 ns\n",
        );
        let second = usage.sample(procs, 10_000);
        assert_eq!(second[&5].gpu_pct, Some(50.0));
        assert_eq!(second[&6].gpu_pct, Some(30.0));
    }

    #[test]
    fn a_restarted_pid_is_a_new_process_with_no_baseline() {
        let tree = ProcTree::new("reuse");
        let mut usage = DrmUsage::new(tree.0.clone());
        tree.write(5, 3, &amdgpu_fd("10", 1, 1_000_000_000));
        usage.sample([(5, 1)], 0);
        tree.write(5, 3, &amdgpu_fd("10", 1, 2_000_000_000));
        assert_eq!(usage.sample([(5, 2)], 10_000)[&5].gpu_pct, None);
    }

    #[test]
    fn a_process_without_a_drm_fd_is_not_rescanned_on_the_next_tick() {
        let tree = ProcTree::new("rescan");
        let mut usage = DrmUsage::new(tree.0.clone());
        tree.write(9, 3, "pos:\t0\nflags:\t02\n");
        assert!(usage.sample([(9, 1)], 0).is_empty());

        // A DRM fd appearing later stays invisible until the staggered rescan.
        tree.write(9, 4, &amdgpu_fd("10", 1, 1));
        assert!(usage.sample([(9, 1)], 10_000).is_empty());

        let mut seen_at = None;
        for tick in 3..=(2 * DrmUsage::RESCAN_TICKS + 3) {
            if usage
                .sample([(9, 1)], tick as i64 * 10_000)
                .contains_key(&9)
            {
                seen_at = Some(tick);
                break;
            }
        }
        let seen_at = seen_at.expect("rescanned eventually");
        assert!(seen_at >= DrmUsage::RESCAN_TICKS);
    }

    #[test]
    fn exited_processes_are_forgotten() {
        let tree = ProcTree::new("exit");
        let mut usage = DrmUsage::new(tree.0.clone());
        tree.write(5, 3, &amdgpu_fd("10", 1, 1));
        usage.sample([(5, 1)], 0);
        usage.sample([], 10_000);
        assert!(usage.scanned.is_empty());
        assert!(usage.engine_rates.is_empty());
    }
}
