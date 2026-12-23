//! Per-process usage from `/proc`: CPU time and resident memory from
//! `stat` / `statm`, storage I/O from the best source the agent may read
//! (taskstats netlink for every process, else `/proc/<pid>/io` for the
//! agent user's own processes), attributed to apps and systemd services.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sysinfo::Process;
use uplink_core::identity::{AppIdentity, ProcessKey};
use uplink_core::time::now_unix_ms;
use uplink_proto::resources::{ProcessIoScope, ProcessStats};

use super::taskstats::{IoCounters, TaskstatsClient};
use crate::error::SourceError;
use crate::network::linux::cgroup::{identity_unit, CgroupInfo};
use crate::network::linux::procfs::ProcFs;
use crate::resources::common::{AppKey, AppKind, ProcessUsageRow, ProcessUsageTick};

/// Fields of `/proc/<pid>/stat` that usage needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcStat {
    pub comm: String,
    pub ppid: u32,
    /// `utime + stime` in clock ticks.
    pub cpu_ticks: u64,
    pub start_ticks: u64,
}

/// `comm` may contain spaces and parentheses, so it spans from the first `(`
/// to the last `)` and the numbered fields are counted after that.
pub fn parse_stat(stat: &str) -> Option<ProcStat> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?.to_owned();
    let mut fields = stat.get(close + 1..)?.split_ascii_whitespace();
    // The first field after `)` is #3 (state).
    let ppid = fields.nth(1)?.parse().ok()?;
    let utime: u64 = fields.nth(9)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    let start_ticks = fields.nth(6)?.parse().ok()?;
    Some(ProcStat {
        comm,
        ppid,
        cpu_ticks: utime.saturating_add(stime),
        start_ticks,
    })
}

/// Resident pages (second field of `/proc/<pid>/statm`).
pub fn parse_statm_resident(statm: &str) -> Option<u64> {
    statm.split_ascii_whitespace().nth(1)?.parse().ok()
}

/// `read_bytes` / `write_bytes` of `/proc/<pid>/io`.
pub fn parse_io_counters(io: &str) -> Option<IoCounters> {
    let field = |name: &str| {
        io.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|value| value.trim().parse().ok())
    };
    Some(IoCounters {
        read_bytes: field("read_bytes:")?,
        write_bytes: field("write_bytes:")?,
    })
}

/// First `cmdline` argument.
fn argv0(cmdline: &str) -> Option<&str> {
    cmdline.split('\0').next().filter(|arg| !arg.is_empty())
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// One process as `/proc` reports it.
#[derive(Debug, Clone)]
pub struct ProcSample {
    pub pid: u32,
    pub start_ticks: u64,
    pub app: Arc<AppKey>,
    pub cpu_time_ns: u64,
    pub memory_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ProcScan {
    pub processes: Vec<ProcSample>,
    /// `/proc` does not list PID 1, so a `hidepid` mount hides other users.
    pub limited: bool,
}

/// Walks `/proc` and attributes each process once per lifetime.
pub struct ProcTable {
    proc: ProcFs,
    clk_tck: u64,
    page_size: u64,
    apps: HashMap<ProcessKey, Arc<AppKey>>,
    kernel: Arc<AppKey>,
}

impl ProcTable {
    pub fn new(proc: ProcFs) -> Self {
        // SAFETY: `sysconf` only reads system constants.
        let (clk_tck, page_size) = unsafe {
            (
                libc::sysconf(libc::_SC_CLK_TCK),
                libc::sysconf(libc::_SC_PAGESIZE),
            )
        };
        Self::with_units(
            proc,
            u64::try_from(clk_tck)
                .ok()
                .filter(|v| *v > 0)
                .unwrap_or(100),
            u64::try_from(page_size)
                .ok()
                .filter(|v| *v > 0)
                .unwrap_or(4096),
        )
    }

    fn with_units(proc: ProcFs, clk_tck: u64, page_size: u64) -> Self {
        let kernel = Arc::new(AppKey {
            id: AppIdentity::derive_id("[kernel]", None, None),
            label: "Kernel threads".to_owned(),
            kind: AppKind::System,
            exe_path: None,
            service: None,
        });
        Self {
            proc,
            clk_tck,
            page_size,
            apps: HashMap::new(),
            kernel,
        }
    }

    pub fn scan(&mut self) -> Result<ProcScan, SourceError> {
        let pids = self.proc.pids();
        if pids.is_empty() {
            return Err(SourceError::Unavailable("/proc lists no processes".into()));
        }
        let limited = !pids.contains(&1);
        let mut processes = Vec::with_capacity(pids.len());
        let mut live = HashSet::with_capacity(pids.len());
        for pid in pids {
            // Processes exit between listing and reading; skip them silently.
            let Some(stat) = self
                .proc
                .read(&format!("{pid}/stat"))
                .and_then(|text| parse_stat(&text))
            else {
                continue;
            };
            let Some(resident) = self
                .proc
                .read(&format!("{pid}/statm"))
                .and_then(|text| parse_statm_resident(&text))
            else {
                continue;
            };
            let key = ProcessKey {
                pid,
                start_time_ticks: stat.start_ticks,
            };
            let app = match self.apps.get(&key) {
                Some(app) => Arc::clone(app),
                None => {
                    let app = self.attribute(pid, &stat);
                    self.apps.insert(key, Arc::clone(&app));
                    app
                }
            };
            live.insert(key);
            processes.push(ProcSample {
                pid,
                start_ticks: stat.start_ticks,
                app,
                cpu_time_ns: (u128::from(stat.cpu_ticks) * 1_000_000_000 / u128::from(self.clk_tck))
                    as u64,
                memory_bytes: resident.saturating_mul(self.page_size),
            });
        }
        self.apps.retain(|key, _| live.contains(key));
        Ok(ProcScan { processes, limited })
    }

    fn attribute(&self, pid: u32, stat: &ProcStat) -> Arc<AppKey> {
        if pid == 2 || stat.ppid == 2 {
            return Arc::clone(&self.kernel);
        }
        let exe = self.proc.exe_path(pid);
        let cmdline = self
            .proc
            .read(&format!("{pid}/cmdline"))
            .unwrap_or_default();
        if exe.is_none() && cmdline.is_empty() {
            return Arc::clone(&self.kernel);
        }
        let unit = self
            .proc
            .cgroup_path(pid)
            .and_then(|path| CgroupInfo::from_path(&path).unit);
        Arc::new(Self::app_key(exe, argv0(&cmdline), &stat.comm, unit))
    }

    fn app_key(
        exe: Option<String>,
        argv0: Option<&str>,
        comm: &str,
        unit: Option<String>,
    ) -> AppKey {
        // An unreadable exe falls back to an absolute argv[0], then to the
        // bracketed comm the network pillar also uses.
        let identity_path = exe
            .clone()
            .or_else(|| argv0.filter(|arg| arg.starts_with('/')).map(str::to_owned))
            .unwrap_or_else(|| format!("[{comm}]"));
        let identity = unit.as_deref().and_then(identity_unit);
        let service = unit.as_deref().filter(|unit| unit.ends_with(".service"));
        let (label, kind) = match service {
            Some(unit) => (unit.to_owned(), AppKind::Service),
            None => {
                let label = exe
                    .as_deref()
                    .map(file_name)
                    .or_else(|| argv0.map(file_name))
                    .filter(|name| !name.is_empty())
                    .unwrap_or(comm);
                (label.to_owned(), AppKind::App)
            }
        };
        let mut key = AppKey::derive(label, kind, Some(identity_path), None, identity);
        key.exe_path = exe;
        key
    }
}

/// A source of cumulative per-process storage I/O.
pub trait ProcessIoReader: Send {
    fn scope(&self) -> ProcessIoScope;

    /// `None` when this process's counters cannot be read; never a zero.
    fn read(&mut self, pid: u32) -> Option<IoCounters>;
}

struct TaskstatsReader(TaskstatsClient);

impl ProcessIoReader for TaskstatsReader {
    fn scope(&self) -> ProcessIoScope {
        ProcessIoScope::Disk
    }

    fn read(&mut self, pid: u32) -> Option<IoCounters> {
        self.0.io(pid).ok().flatten()
    }
}

/// `/proc/<pid>/io`, readable for the agent user's own processes only.
struct ProcIoReader(ProcFs);

impl ProcessIoReader for ProcIoReader {
    fn scope(&self) -> ProcessIoScope {
        ProcessIoScope::OwnProcessesOnly
    }

    fn read(&mut self, pid: u32) -> Option<IoCounters> {
        parse_io_counters(&self.0.read(&format!("{pid}/io"))?)
    }
}

struct NoIoReader;

impl ProcessIoReader for NoIoReader {
    fn scope(&self) -> ProcessIoScope {
        ProcessIoScope::Unavailable
    }

    fn read(&mut self, _pid: u32) -> Option<IoCounters> {
        None
    }
}

/// Taskstats when the kernel answers a query for this process, else `None`.
fn probe_taskstats() -> Option<Box<dyn ProcessIoReader>> {
    let mut client = TaskstatsClient::open()
        .map_err(|err| tracing::debug!(error = %err, "taskstats unavailable"))
        .ok()?;
    match client.io(std::process::id()) {
        Ok(Some(_)) => Some(Box::new(TaskstatsReader(client))),
        other => {
            tracing::debug!(result = ?other, "taskstats query refused");
            None
        }
    }
}

/// Widest working I/O source: taskstats, then the agent's own `/proc/*/io`.
fn choose_reader(
    proc: &ProcFs,
    taskstats: Option<Box<dyn ProcessIoReader>>,
) -> Box<dyn ProcessIoReader> {
    if let Some(reader) = taskstats {
        return reader;
    }
    if proc.read("self/io").is_some() {
        return Box::new(ProcIoReader(proc.clone()));
    }
    Box::new(NoIoReader)
}

/// Cumulative counters -> per-second rates between observations.
#[derive(Debug, Default)]
struct IoRates {
    previous: HashMap<ProcessKey, IoCounters>,
    at: Option<Instant>,
}

impl IoRates {
    /// Shorter gaps make byte deltas too coarse to be a rate.
    const MIN_INTERVAL: Duration = Duration::from_millis(200);

    /// Rates (read, write bytes per second) per pid. Empty for the first
    /// observation and for gaps under [`Self::MIN_INTERVAL`], which keep the
    /// earlier baseline.
    fn observe(
        &mut self,
        now: Instant,
        counters: Vec<(ProcessKey, IoCounters)>,
    ) -> HashMap<u32, (f64, f64)> {
        let mut rates = HashMap::new();
        if let Some(at) = self.at {
            let secs = now.saturating_duration_since(at);
            if secs < Self::MIN_INTERVAL {
                return rates;
            }
            let secs = secs.as_secs_f64();
            for (key, now_counters) in &counters {
                if let Some(before) = self.previous.get(key) {
                    if now_counters.read_bytes >= before.read_bytes
                        && now_counters.write_bytes >= before.write_bytes
                    {
                        rates.insert(
                            key.pid,
                            (
                                (now_counters.read_bytes - before.read_bytes) as f64 / secs,
                                (now_counters.write_bytes - before.write_bytes) as f64 / secs,
                            ),
                        );
                    }
                }
            }
        }
        self.previous = counters.into_iter().collect();
        self.at = Some(now);
        rates
    }
}

/// Everything the sampler needs for usage ticks and the live process table.
pub struct ProcessUsageSource {
    proc: ProcFs,
    table: ProcTable,
    reader: Box<dyn ProcessIoReader>,
    reader_chosen_at: Instant,
    rates: IoRates,
    limited_reported: bool,
}

impl ProcessUsageSource {
    const RESELECT_AFTER: Duration = Duration::from_secs(60 * 60);

    pub fn new(proc: ProcFs) -> Self {
        let reader = choose_reader(&proc, probe_taskstats());
        Self {
            table: ProcTable::new(proc.clone()),
            proc,
            reader,
            reader_chosen_at: Instant::now(),
            rates: IoRates::default(),
            limited_reported: false,
        }
    }

    pub fn io_scope(&self) -> ProcessIoScope {
        self.reader.scope()
    }

    fn reselect_if_due(&mut self, now: Instant) {
        if now.saturating_duration_since(self.reader_chosen_at) >= Self::RESELECT_AFTER {
            self.reader = choose_reader(&self.proc, probe_taskstats());
            self.reader_chosen_at = now;
        }
    }

    pub fn tick(
        &mut self,
        logical_cpus: u32,
        memory_used_bytes: u64,
    ) -> Result<ProcessUsageTick, SourceError> {
        self.reselect_if_due(Instant::now());
        let scan = self.table.scan()?;
        if scan.limited && !self.limited_reported {
            self.limited_reported = true;
            tracing::warn!("process list limited by /proc hidepid");
        }
        let rows = scan
            .processes
            .into_iter()
            .map(|sample| {
                let io = self.reader.read(sample.pid);
                ProcessUsageRow {
                    pid: sample.pid,
                    start_time_ticks: sample.start_ticks,
                    app: sample.app,
                    cpu_time_ns: sample.cpu_time_ns,
                    memory_bytes: sample.memory_bytes,
                    io_read_bytes: io.map(|counters| counters.read_bytes),
                    io_write_bytes: io.map(|counters| counters.write_bytes),
                    // Filled from DRM fdinfo by the sampler after the scan.
                    gpu_pct: None,
                    gpu_memory_bytes: None,
                }
            })
            .collect();
        Ok(ProcessUsageTick {
            ts_unix_ms: now_unix_ms(),
            logical_cpus,
            rows,
            memory_used_bytes,
            io_scope: self.reader.scope(),
            gpu: None,
        })
    }

    /// Reads I/O for the refreshed processes and returns the live-table context.
    pub fn live_context<'a>(
        &mut self,
        processes: impl Iterator<Item = (u32, &'a Process)>,
        logical_cpus: usize,
    ) -> LiveProcessContext {
        let counters = processes
            .filter_map(|(pid, process)| {
                let counters = self.reader.read(pid)?;
                Some((
                    ProcessKey {
                        pid,
                        start_time_ticks: process.start_time(),
                    },
                    counters,
                ))
            })
            .collect();
        LiveProcessContext {
            logical_cpus: logical_cpus.max(1) as f64,
            io_bps: self.rates.observe(Instant::now(), counters),
            proc: self.proc.clone(),
        }
    }
}

/// Fills the machine-share CPU, I/O rate and service fields of live rows.
pub struct LiveProcessContext {
    logical_cpus: f64,
    io_bps: HashMap<u32, (f64, f64)>,
    proc: ProcFs,
}

impl LiveProcessContext {
    pub fn apply(&self, stats: &mut ProcessStats) {
        stats.cpu_total_pct = Some((stats.cpu_pct / self.logical_cpus).clamp(0.0, 100.0));
        if let Some((read, write)) = self.io_bps.get(&stats.pid) {
            stats.disk_read_bps = Some(*read);
            stats.disk_write_bps = Some(*write);
        }
    }

    /// Service names for the rows that are returned (not the whole table).
    pub fn fill_services(&self, processes: &mut [ProcessStats]) {
        for stats in processes {
            stats.service = self
                .proc
                .cgroup_path(stats.pid)
                .and_then(|path| CgroupInfo::from_path(&path).unit)
                .filter(|unit| unit.ends_with(".service"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = include_str!("../../../tests/fixtures/resources/proc_pid_stat");
    const STATM: &str = include_str!("../../../tests/fixtures/resources/proc_pid_statm");
    const CGROUP_SERVICE: &str =
        include_str!("../../../tests/fixtures/resources/proc_pid_cgroup_service");
    const CGROUP_USER: &str =
        include_str!("../../../tests/fixtures/resources/proc_pid_cgroup_user");

    #[test]
    fn stat_with_spaces_and_parentheses_in_comm() {
        let stat = parse_stat(STAT).unwrap();
        assert_eq!(stat.comm, "my (weird) app");
        assert_eq!(stat.ppid, 1);
        assert_eq!(stat.cpu_ticks, 200);
        assert_eq!(stat.start_ticks, 987_654);
        assert_eq!(parse_statm_resident(STATM), Some(2500));
        assert!(parse_stat("1 (x) S 1").is_none());
    }

    #[test]
    fn io_counters_parse() {
        let io = "rchar: 10\nwchar: 20\nsyscr: 1\nsyscw: 2\nread_bytes: 4096\nwrite_bytes: 8192\ncancelled_write_bytes: 0\n";
        assert_eq!(
            parse_io_counters(io),
            Some(IoCounters {
                read_bytes: 4096,
                write_bytes: 8192
            })
        );
        assert_eq!(parse_io_counters("rchar: 1\n"), None);
    }

    fn unit_of(cgroup: &str) -> Option<String> {
        crate::network::linux::procfs::parse_cgroup_v2_path(cgroup)
            .and_then(|path| CgroupInfo::from_path(&path).unit)
    }

    #[test]
    fn services_apps_and_kernel_threads_are_attributed() {
        let service = ProcTable::app_key(
            Some("/usr/sbin/nginx".into()),
            Some("nginx: master"),
            "nginx",
            unit_of(CGROUP_SERVICE),
        );
        assert_eq!(service.kind, AppKind::Service);
        assert_eq!(service.label, "nginx.service");
        assert_eq!(service.service.as_deref(), Some("nginx.service"));

        let app = ProcTable::app_key(
            None,
            Some("/usr/lib/firefox/firefox"),
            "firefox",
            unit_of(CGROUP_USER),
        );
        assert_eq!(app.kind, AppKind::App);
        assert_eq!(app.label, "firefox");
        assert_eq!(app.exe_path, None);
        let by_argv_only = ProcTable::app_key(None, None, "mystery", None);
        assert_eq!(by_argv_only.label, "mystery");
    }

    #[test]
    fn scan_reads_a_synthetic_proc_tree() {
        let root = std::env::temp_dir().join(format!("uplink-proc-scan-{}", std::process::id()));
        let write = |pid: u32, file: &str, body: &str| {
            let dir = root.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(file), body).unwrap();
        };
        write(4242, "stat", STAT);
        write(4242, "statm", STATM);
        write(4242, "cmdline", "/usr/sbin/nginx\0-g\0");
        write(4242, "cgroup", CGROUP_SERVICE);
        write(
            2,
            "stat",
            "2 (kthreadd) S 0 0 0 0 -1 2129984 0 0 0 0 0 5 0 0 20 0 1 0 100 0 0 0\n",
        );
        write(2, "statm", "0 0 0 0 0 0 0\n");
        write(
            77,
            "stat",
            "77 (kworker/0:1) I 2 0 0 0 -1 69238880 0 0 0 0 0 5 0 0 20 0 1 0 100 0 0 0\n",
        );
        write(77, "statm", "0 0 0 0 0 0 0\n");

        let mut table = ProcTable::with_units(ProcFs::new(&root), 100, 4096);
        let scan = table.scan().unwrap();
        let _ = std::fs::remove_dir_all(&root);

        assert!(scan.limited);
        let nginx = scan.processes.iter().find(|p| p.pid == 4242).unwrap();
        assert_eq!(nginx.cpu_time_ns, 2_000_000_000);
        assert_eq!(nginx.memory_bytes, 2500 * 4096);
        assert_eq!(nginx.app.kind, AppKind::Service);
        let kernel: Vec<_> = scan
            .processes
            .iter()
            .filter(|p| p.app.kind == AppKind::System)
            .collect();
        assert_eq!(kernel.len(), 2);
        assert_eq!(kernel[0].app.label, "Kernel threads");
    }

    #[test]
    fn without_taskstats_the_scope_is_own_processes_only() {
        let root = std::env::temp_dir().join(format!("uplink-proc-io-{}", std::process::id()));
        std::fs::create_dir_all(root.join("self")).unwrap();
        std::fs::write(root.join("self/io"), "read_bytes: 1\nwrite_bytes: 2\n").unwrap();
        std::fs::create_dir_all(root.join("500")).unwrap();
        let mut reader = choose_reader(&ProcFs::new(&root), None);
        assert_eq!(reader.scope(), ProcessIoScope::OwnProcessesOnly);
        // Another user's process has no readable io file: unknown, never 0.
        assert_eq!(reader.read(500), None);
        std::fs::create_dir_all(root.join("501")).unwrap();
        std::fs::write(root.join("501/io"), "read_bytes: 5\nwrite_bytes: 6\n").unwrap();
        assert_eq!(reader.read(501).map(|c| c.read_bytes), Some(5));
        let _ = std::fs::remove_dir_all(&root);

        let empty = std::env::temp_dir().join(format!("uplink-proc-none-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            choose_reader(&ProcFs::new(&empty), None).scope(),
            ProcessIoScope::Unavailable
        );
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn io_rates_skip_first_tiny_and_reset_observations() {
        let t0 = Instant::now();
        let key = ProcessKey {
            pid: 1,
            start_time_ticks: 1,
        };
        let counters = |read, write| {
            vec![(
                key,
                IoCounters {
                    read_bytes: read,
                    write_bytes: write,
                },
            )]
        };
        let mut rates = IoRates::default();
        assert!(rates.observe(t0, counters(100, 100)).is_empty());
        assert!(rates
            .observe(t0 + Duration::from_millis(50), counters(900, 900))
            .is_empty());
        let out = rates.observe(t0 + Duration::from_secs(2), counters(2100, 300));
        assert_eq!(out.get(&1), Some(&(1000.0, 100.0)));
        assert!(rates
            .observe(t0 + Duration::from_secs(4), counters(10, 10))
            .is_empty());
    }

    #[test]
    fn live_context_derives_machine_share_and_io() {
        let context = LiveProcessContext {
            logical_cpus: 4.0,
            io_bps: HashMap::from([(7, (10.0, 20.0))]),
            proc: ProcFs::new("/nonexistent"),
        };
        let mut stats = ProcessStats {
            pid: 7,
            start_time_ticks: 0,
            name: String::new(),
            exe_path: None,
            app_identity_id: None,
            cpu_pct: 200.0,
            memory_bytes: 0,
            disk_read_bps: None,
            disk_write_bps: None,
            gpu_pct: None,
            ppid: None,
            cpu_total_pct: None,
            service: None,
        };
        context.apply(&mut stats);
        assert_eq!(stats.cpu_total_pct, Some(50.0));
        assert_eq!(stats.disk_write_bps, Some(20.0));
        stats.pid = 8;
        stats.disk_read_bps = None;
        context.apply(&mut stats);
        assert_eq!(stats.disk_read_bps, None);
    }
}
