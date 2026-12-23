//! Per-process usage history contract: what an OS source reports each tick
//! ([`ProcessUsageTick`]) and how [`ProcessUsageAggregator`] turns it into a
//! compact top-N row set per metric for storage.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use uplink_core::identity::{AppIdentity, ProcessKey, UNKNOWN_PROCESS_ID};
use uplink_proto::query::UnixMs;
use uplink_proto::resources::ProcessIoScope;

/// Cadence of [`crate::resources::ResourceSampler::process_usage`] ticks.
pub const PROCESS_USAGE_TICK: Duration = Duration::from_secs(10);

/// Apps kept per metric and tick; the rest of the usage lands in `Other`.
pub const TOP_APPS: usize = 10;

/// Upper bound on processes tracked between ticks. Beyond it the processes
/// holding the least memory are dropped, so their usage only shows in the
/// totals and `Other`.
pub const MAX_TRACKED_PROCESSES: usize = 8192;

/// Upper bound on distinct apps accumulated per tick and metric.
pub const MAX_APPS: usize = 4096;

/// Store id of the synthetic app holding everything outside the top apps.
pub const OTHER_APP_ID: &str = "__other";

/// Store id of the synthetic app holding the machine-wide total.
pub const TOTAL_APP_ID: &str = "__total";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppKind {
    /// A plain executable.
    App,
    /// A Windows service or systemd unit, keyed together with its executable.
    Service,
    /// Kernel and other system-owned work with no executable.
    System,
}

impl AppKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Service => "service",
            Self::System => "system",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "app" => Some(Self::App),
            "service" => Some(Self::Service),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

/// What processes fold into: one executable, or one service hosted by a
/// shared executable (every `svchost.exe` service is its own entry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppKey {
    pub id: String,
    pub label: String,
    pub kind: AppKind,
    pub exe_path: Option<String>,
    pub service: Option<String>,
}

impl AppKey {
    /// Builds the key with an id matching the network pillar's app ids
    /// ([`AppIdentity::derive_id`]); a missing executable maps to the shared
    /// unknown-process id.
    pub fn derive(
        label: impl Into<String>,
        kind: AppKind,
        exe_path: Option<String>,
        windows_service: Option<String>,
        systemd_unit: Option<String>,
    ) -> Self {
        let id = match exe_path.as_deref().filter(|path| !path.trim().is_empty()) {
            Some(path) => {
                AppIdentity::derive_id(path, windows_service.as_deref(), systemd_unit.as_deref())
            }
            None => UNKNOWN_PROCESS_ID.to_owned(),
        };
        Self {
            id,
            label: label.into(),
            kind,
            exe_path,
            service: windows_service.or(systemd_unit),
        }
    }
}

/// One process with the cumulative counters the OS reports.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessUsageRow {
    pub pid: u32,
    pub start_time_ticks: u64,
    pub app: Arc<AppKey>,
    pub cpu_time_ns: u64,
    pub memory_bytes: u64,
    pub io_read_bytes: Option<u64>,
    pub io_write_bytes: Option<u64>,
    /// Percent of adapter time averaged over the tick; `None` where the OS has no per-process GPU feed.
    pub gpu_pct: Option<f64>,
    /// Dedicated GPU bytes averaged over the tick; `None` where the OS has no per-process GPU feed.
    pub gpu_memory_bytes: Option<u64>,
}

impl ProcessUsageRow {
    fn key(&self) -> ProcessKey {
        ProcessKey {
            pid: self.pid,
            start_time_ticks: self.start_time_ticks,
        }
    }

    fn io_total(&self) -> Option<u64> {
        match (self.io_read_bytes, self.io_write_bytes) {
            (None, None) => None,
            (read, write) => Some(read.unwrap_or(0).saturating_add(write.unwrap_or(0))),
        }
    }
}

/// One reading of every process on the machine.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessUsageTick {
    pub ts_unix_ms: UnixMs,
    pub logical_cpus: u32,
    pub rows: Vec<ProcessUsageRow>,
    pub memory_used_bytes: u64,
    pub io_scope: ProcessIoScope,
    /// Machine-wide GPU totals the per-process figures are capped to; `None` without a GPU feed,
    /// which records no GPU history.
    pub gpu: Option<GpuTotals>,
}

/// Machine-wide GPU readings for one usage tick. Each is `None` when the host reports no
/// such figure; the matching per-app history is then not recorded.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GpuTotals {
    /// Busiest adapter's utilisation in percent of adapter time.
    pub util_pct: Option<f64>,
    /// Dedicated usage summed over every adapter.
    pub memory_bytes: Option<u64>,
}

/// One process's GPU reading from a single sample.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProcessGpu {
    pub gpu_pct: Option<f64>,
    pub memory_bytes: Option<u64>,
}

/// Averages the GPU samples that arrive between two usage ticks. A process absent from a
/// sample counts as 0 for it, and a sample whose read failed is not recorded at all.
#[derive(Debug, Default)]
pub struct GpuWindow {
    samples: u32,
    util: (f64, u32),
    memory: (f64, u32),
    per_pid: HashMap<u32, (f64, f64)>,
}

/// What [`GpuWindow::take`] hands the usage tick.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuAverage {
    pub totals: GpuTotals,
    per_pid: HashMap<u32, ProcessGpu>,
}

impl GpuAverage {
    /// Stamps the averaged per-process figures onto the tick's rows.
    pub fn apply(&self, rows: &mut [ProcessUsageRow]) {
        for row in rows {
            if let Some(gpu) = self.per_pid.get(&row.pid) {
                row.gpu_pct = gpu.gpu_pct;
                row.gpu_memory_bytes = gpu.memory_bytes;
            }
        }
    }
}

impl GpuWindow {
    pub fn record(
        &mut self,
        totals: GpuTotals,
        per_pid: impl IntoIterator<Item = (u32, ProcessGpu)>,
    ) {
        self.samples = self.samples.saturating_add(1);
        if let Some(util) = totals.util_pct {
            self.util = (self.util.0 + util, self.util.1 + 1);
        }
        if let Some(bytes) = totals.memory_bytes {
            self.memory = (self.memory.0 + bytes as f64, self.memory.1 + 1);
        }
        for (pid, gpu) in per_pid {
            if !self.per_pid.contains_key(&pid) && self.per_pid.len() >= MAX_TRACKED_PROCESSES {
                continue;
            }
            let entry = self.per_pid.entry(pid).or_default();
            entry.0 += gpu.gpu_pct.unwrap_or(0.0);
            entry.1 += gpu.memory_bytes.unwrap_or(0) as f64;
        }
    }

    /// The average over every sample since the previous call, starting a new window; `None`
    /// when nothing was recorded.
    pub fn take(&mut self) -> Option<GpuAverage> {
        let window = std::mem::take(self);
        if window.samples == 0 {
            return None;
        }
        let samples = f64::from(window.samples);
        let mean = |(sum, n): (f64, u32)| (n > 0).then(|| sum / f64::from(n));
        Some(GpuAverage {
            totals: GpuTotals {
                util_pct: mean(window.util),
                memory_bytes: mean(window.memory).map(|bytes| bytes as u64),
            },
            per_pid: window
                .per_pid
                .into_iter()
                .map(|(pid, (pct, bytes))| {
                    (
                        pid,
                        ProcessGpu {
                            gpu_pct: Some(pct / samples),
                            memory_bytes: Some((bytes / samples) as u64),
                        },
                    )
                })
                .collect(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UsageMetric {
    /// Percent of the whole machine.
    Cpu,
    /// Bytes resident.
    Memory,
    /// Bytes per second read plus written.
    Io,
    /// Percent of adapter time.
    Gpu,
    /// Dedicated GPU bytes.
    GpuMemory,
}

impl UsageMetric {
    pub const ALL: [Self; 5] = [
        Self::Cpu,
        Self::Memory,
        Self::Io,
        Self::Gpu,
        Self::GpuMemory,
    ];

    /// Stable id persisted by the store.
    pub fn id(self) -> i64 {
        match self {
            Self::Cpu => 0,
            Self::Memory => 1,
            Self::Io => 2,
            Self::Gpu => 3,
            Self::GpuMemory => 4,
        }
    }

    pub fn from_id(id: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|metric| metric.id() == id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageApp {
    App(Arc<AppKey>),
    Other,
    Total,
}

impl UsageApp {
    pub fn id(&self) -> &str {
        match self {
            Self::App(key) => &key.id,
            Self::Other => OTHER_APP_ID,
            Self::Total => TOTAL_APP_ID,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageRow {
    pub metric: UsageMetric,
    pub app: UsageApp,
    pub value: f64,
}

/// The rows one tick contributes to storage.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageTickRows {
    pub ts_unix_ms: UnixMs,
    pub rows: Vec<UsageRow>,
}

#[derive(Debug, Clone, Copy)]
struct Previous {
    cpu_time_ns: u64,
    io_total: Option<u64>,
}

/// Turns cumulative per-process counters into per-app rates. Keeps only the
/// previous counters of live processes, rebuilt each tick.
#[derive(Debug, Default)]
pub struct ProcessUsageAggregator {
    previous: HashMap<ProcessKey, Previous>,
    previous_ts: Option<UnixMs>,
}

/// Per-app accumulator of one metric within a tick.
#[derive(Default)]
struct MetricTotals {
    total: f64,
    apps: HashMap<String, (Arc<AppKey>, f64)>,
}

impl MetricTotals {
    fn add(&mut self, app: &Arc<AppKey>, value: f64) {
        self.total += value;
        if let Some((_, sum)) = self.apps.get_mut(&app.id) {
            *sum += value;
        } else if self.apps.len() < MAX_APPS {
            self.apps.insert(app.id.clone(), (Arc::clone(app), value));
        }
    }

    /// Scales every app down by `cap / sum` when their sum exceeds `cap`, keeping the ratios, so
    /// over-reporting processes never stack above the machine-wide figure.
    fn cap_to(&mut self, cap: f64) {
        if self.total <= cap || self.total <= 0.0 {
            return;
        }
        let factor = cap.max(0.0) / self.total;
        for (_, value) in self.apps.values_mut() {
            *value *= factor;
        }
        self.total = cap.max(0.0);
    }

    /// Top apps by value, then `Other` and `Total`.
    fn into_rows(self, metric: UsageMetric, total: f64, out: &mut Vec<UsageRow>) {
        let mut apps: Vec<_> = self
            .apps
            .into_values()
            .filter(|(_, value)| *value > 0.0)
            .collect();
        apps.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
        apps.truncate(TOP_APPS);
        let shown: f64 = apps.iter().map(|(_, value)| value).sum();
        for (app, value) in apps {
            out.push(UsageRow {
                metric,
                app: UsageApp::App(app),
                value,
            });
        }
        out.push(UsageRow {
            metric,
            app: UsageApp::Other,
            value: (total - shown).max(0.0),
        });
        out.push(UsageRow {
            metric,
            app: UsageApp::Total,
            value: total,
        });
    }
}

impl ProcessUsageAggregator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Processes tracked for the next tick.
    pub fn tracked(&self) -> usize {
        self.previous.len()
    }

    /// Folds one tick. `None` for the first tick and for a tick whose
    /// timestamp does not advance, since rates need a previous reading.
    pub fn observe(&mut self, tick: ProcessUsageTick) -> Option<UsageTickRows> {
        let previous = std::mem::take(&mut self.previous);
        let previous_ts = self.previous_ts.replace(tick.ts_unix_ms);

        let mut rows = tick.rows;
        if rows.len() > MAX_TRACKED_PROCESSES {
            rows.select_nth_unstable_by(MAX_TRACKED_PROCESSES, |a, b| {
                b.memory_bytes.cmp(&a.memory_bytes)
            });
            rows.truncate(MAX_TRACKED_PROCESSES);
        }

        let mut current = HashMap::with_capacity(rows.len());
        for row in &rows {
            current.insert(
                row.key(),
                Previous {
                    cpu_time_ns: row.cpu_time_ns,
                    io_total: row.io_total(),
                },
            );
        }

        let wall_ms = previous_ts
            .map(|ts| tick.ts_unix_ms - ts)
            .filter(|ms| *ms > 0);
        let result = wall_ms.map(|wall_ms| {
            let wall_secs = wall_ms as f64 / 1000.0;
            let cpus = f64::from(tick.logical_cpus.max(1));
            let mut cpu = MetricTotals::default();
            let mut memory = MetricTotals::default();
            let mut io = MetricTotals::default();
            let mut gpu = MetricTotals::default();
            let mut gpu_memory = MetricTotals::default();
            for row in &rows {
                memory.add(&row.app, row.memory_bytes as f64);
                if let Some(pct) = row.gpu_pct {
                    gpu.add(&row.app, pct);
                }
                if let Some(bytes) = row.gpu_memory_bytes {
                    gpu_memory.add(&row.app, bytes as f64);
                }
                let Some(before) = previous.get(&row.key()) else {
                    continue;
                };
                let cpu_secs = row.cpu_time_ns.saturating_sub(before.cpu_time_ns) as f64 / 1e9;
                cpu.add(&row.app, cpu_secs / (wall_secs * cpus) * 100.0);
                if let (Some(now), Some(then)) = (row.io_total(), before.io_total) {
                    io.add(&row.app, now.saturating_sub(then) as f64 / wall_secs);
                }
            }

            let mut out = Vec::new();
            let cpu_total = cpu.total;
            cpu.into_rows(UsageMetric::Cpu, cpu_total, &mut out);
            memory.into_rows(UsageMetric::Memory, tick.memory_used_bytes as f64, &mut out);
            if tick.io_scope != ProcessIoScope::Unavailable {
                let io_total = io.total;
                io.into_rows(UsageMetric::Io, io_total, &mut out);
            }
            if let Some(totals) = tick.gpu {
                if let Some(util) = totals.util_pct {
                    gpu.cap_to(util);
                    gpu.into_rows(UsageMetric::Gpu, util, &mut out);
                }
                if let Some(bytes) = totals.memory_bytes {
                    gpu_memory.cap_to(bytes as f64);
                    gpu_memory.into_rows(UsageMetric::GpuMemory, bytes as f64, &mut out);
                }
            }
            UsageTickRows {
                ts_unix_ms: tick.ts_unix_ms,
                rows: out,
            }
        });

        self.previous = current;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: u64 = 1_000_000_000;

    fn key(name: &str, service: Option<&str>) -> Arc<AppKey> {
        Arc::new(AppKey::derive(
            name,
            if service.is_some() {
                AppKind::Service
            } else {
                AppKind::App
            },
            Some(format!("C:\\bin\\{name}.exe")),
            service.map(str::to_owned),
            None,
        ))
    }

    fn row(pid: u32, app: &Arc<AppKey>, cpu_secs: u64, memory: u64) -> ProcessUsageRow {
        ProcessUsageRow {
            pid,
            start_time_ticks: 1,
            app: Arc::clone(app),
            cpu_time_ns: cpu_secs * SEC,
            memory_bytes: memory,
            io_read_bytes: Some(0),
            io_write_bytes: Some(0),
            gpu_pct: None,
            gpu_memory_bytes: None,
        }
    }

    fn tick(ts_secs: i64, rows: Vec<ProcessUsageRow>, memory_used: u64) -> ProcessUsageTick {
        ProcessUsageTick {
            ts_unix_ms: ts_secs * 1000,
            logical_cpus: 8,
            rows,
            memory_used_bytes: memory_used,
            io_scope: ProcessIoScope::AllIo,
            gpu: None,
        }
    }

    fn value(rows: &UsageTickRows, metric: UsageMetric, id: &str) -> Option<f64> {
        rows.rows
            .iter()
            .find(|r| r.metric == metric && r.app.id() == id)
            .map(|r| r.value)
    }

    fn app_count(rows: &UsageTickRows, metric: UsageMetric) -> usize {
        rows.rows
            .iter()
            .filter(|r| r.metric == metric && matches!(r.app, UsageApp::App(_)))
            .count()
    }

    #[test]
    fn cpu_share_is_of_the_whole_machine() {
        let app = key("work", None);
        let mut agg = ProcessUsageAggregator::new();
        assert!(agg
            .observe(tick(0, vec![row(1, &app, 0, 10)], 100))
            .is_none());
        let out = agg
            .observe(tick(10, vec![row(1, &app, 5, 10)], 100))
            .unwrap();
        assert_eq!(value(&out, UsageMetric::Cpu, &app.id), Some(6.25));
    }

    #[test]
    fn processes_fold_into_apps_and_services() {
        let one = key("one", None);
        let host_a = key("svchost", Some("Dnscache"));
        let host_b = key("svchost", Some("Spooler"));
        assert_ne!(host_a.id, host_b.id);
        let rows = |secs| {
            vec![
                row(1, &one, secs, 10),
                row(2, &one, secs, 10),
                row(3, &one, secs, 10),
                row(4, &host_a, secs, 10),
                row(5, &host_b, secs, 10),
            ]
        };
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(tick(0, rows(0), 100));
        let out = agg.observe(tick(10, rows(8), 100)).unwrap();
        assert_eq!(app_count(&out, UsageMetric::Cpu), 3);
        assert_eq!(value(&out, UsageMetric::Memory, &one.id), Some(30.0));
        let total = value(&out, UsageMetric::Cpu, TOTAL_APP_ID).unwrap();
        assert!((total - 5.0 * 8.0 / 80.0 * 100.0).abs() < 1e-9);
    }

    #[test]
    fn top_apps_other_and_total_add_up() {
        let apps: Vec<_> = (0..15).map(|i| key(&format!("app{i}"), None)).collect();
        let build = |secs: u64, io: u64| {
            apps.iter()
                .enumerate()
                .map(|(i, app)| {
                    let mut r = row(
                        i as u32 + 1,
                        app,
                        secs * (i as u64 + 1),
                        100 * (i as u64 + 1),
                    );
                    r.io_read_bytes = Some(io * (i as u64 + 1));
                    r.gpu_pct = Some(i as f64 + 1.0);
                    r.gpu_memory_bytes = Some(100 * (i as u64 + 1));
                    r
                })
                .collect::<Vec<_>>()
        };
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(tick(0, build(0, 0), 100_000));
        let mut second = tick(10, build(1, 1000), 100_000);
        second.gpu = Some(GpuTotals {
            util_pct: Some(500.0),
            memory_bytes: Some(1_000_000),
        });
        let out = agg.observe(second).unwrap();
        for metric in UsageMetric::ALL {
            assert_eq!(app_count(&out, metric), TOP_APPS, "{metric:?}");
            let shown: f64 = out
                .rows
                .iter()
                .filter(|r| r.metric == metric && matches!(r.app, UsageApp::App(_)))
                .map(|r| r.value)
                .sum();
            let other = value(&out, metric, OTHER_APP_ID).unwrap();
            let total = value(&out, metric, TOTAL_APP_ID).unwrap();
            assert!((shown + other - total).abs() < 1e-6, "{metric:?}");
        }
    }

    #[test]
    fn memory_other_clamps_at_zero() {
        let a = key("a", None);
        let b = key("b", None);
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(tick(0, vec![row(1, &a, 0, 600), row(2, &b, 0, 600)], 1000));
        let out = agg
            .observe(tick(10, vec![row(1, &a, 0, 600), row(2, &b, 0, 600)], 1000))
            .unwrap();
        assert_eq!(value(&out, UsageMetric::Memory, OTHER_APP_ID), Some(0.0));
        assert_eq!(value(&out, UsageMetric::Memory, TOTAL_APP_ID), Some(1000.0));
    }

    #[test]
    fn first_sighting_and_reused_pids_contribute_nothing() {
        let app = key("work", None);
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(tick(0, vec![row(1, &app, 100, 10)], 100));
        let mut reused = row(1, &app, 100, 10);
        reused.start_time_ticks = 2;
        let fresh = row(2, &app, 50, 10);
        let out = agg.observe(tick(10, vec![reused, fresh], 100)).unwrap();
        assert_eq!(value(&out, UsageMetric::Cpu, TOTAL_APP_ID), Some(0.0));
        assert_eq!(value(&out, UsageMetric::Io, TOTAL_APP_ID), Some(0.0));
    }

    #[test]
    fn exited_processes_are_forgotten() {
        let app = key("work", None);
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(tick(0, vec![row(1, &app, 0, 10)], 100));
        agg.observe(tick(10, vec![], 100));
        assert_eq!(agg.tracked(), 0);
    }

    #[test]
    fn io_rate_is_bytes_per_second() {
        let app = key("work", None);
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(tick(0, vec![row(1, &app, 0, 10)], 100));
        let mut next = row(1, &app, 0, 10);
        next.io_read_bytes = Some(4000);
        next.io_write_bytes = Some(6000);
        let out = agg.observe(tick(10, vec![next], 100)).unwrap();
        assert_eq!(value(&out, UsageMetric::Io, &app.id), Some(1000.0));
    }

    #[test]
    fn io_is_omitted_without_a_scope() {
        let app = key("work", None);
        let mut agg = ProcessUsageAggregator::new();
        let mut first = tick(0, vec![row(1, &app, 0, 10)], 100);
        first.io_scope = ProcessIoScope::Unavailable;
        agg.observe(first);
        let mut second = tick(10, vec![row(1, &app, 1, 10)], 100);
        second.io_scope = ProcessIoScope::Unavailable;
        let out = agg.observe(second).unwrap();
        assert!(value(&out, UsageMetric::Io, TOTAL_APP_ID).is_none());
    }

    #[test]
    fn process_and_app_counts_stay_bounded() {
        let apps: Vec<_> = (0..5000).map(|i| key(&format!("app{i}"), None)).collect();
        let build = |secs: u64| {
            (0..9000u32)
                .map(|pid| {
                    row(
                        pid,
                        &apps[pid as usize % apps.len()],
                        secs,
                        u64::from(pid) + 1,
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(tick(0, build(0), 100_000_000));
        assert_eq!(agg.tracked(), MAX_TRACKED_PROCESSES);
        let out = agg.observe(tick(10, build(1), 100_000_000)).unwrap();
        assert_eq!(agg.tracked(), MAX_TRACKED_PROCESSES);
        assert_eq!(app_count(&out, UsageMetric::Memory), TOP_APPS);
        let other = value(&out, UsageMetric::Memory, OTHER_APP_ID).unwrap();
        assert!(other > 0.0);
    }

    fn gpu_row(pid: u32, app: &Arc<AppKey>, pct: f64, bytes: u64) -> ProcessUsageRow {
        let mut r = row(pid, app, 0, 10);
        r.gpu_pct = Some(pct);
        r.gpu_memory_bytes = Some(bytes);
        r
    }

    fn gpu_tick(
        ts_secs: i64,
        rows: Vec<ProcessUsageRow>,
        util: f64,
        memory: u64,
    ) -> ProcessUsageTick {
        let mut t = tick(ts_secs, rows, 100);
        t.gpu = Some(GpuTotals {
            util_pct: Some(util),
            memory_bytes: Some(memory),
        });
        t
    }

    fn apps_sum(rows: &UsageTickRows, metric: UsageMetric) -> f64 {
        rows.rows
            .iter()
            .filter(|r| r.metric == metric && matches!(r.app, UsageApp::App(_)))
            .map(|r| r.value)
            .sum()
    }

    #[test]
    fn gpu_percent_sums_an_apps_processes_within_the_total() {
        let app = key("game", None);
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(gpu_tick(0, vec![], 0.0, 0));
        let rows = vec![gpu_row(1, &app, 30.0, 0), gpu_row(2, &app, 25.0, 0)];
        let out = agg.observe(gpu_tick(10, rows, 80.0, 0)).unwrap();
        assert_eq!(value(&out, UsageMetric::Gpu, &app.id), Some(55.0));
        assert_eq!(value(&out, UsageMetric::Gpu, OTHER_APP_ID), Some(25.0));
        assert_eq!(value(&out, UsageMetric::Gpu, TOTAL_APP_ID), Some(80.0));
    }

    #[test]
    fn gpu_percent_over_the_total_scales_every_app_with_ratios_kept() {
        let a = key("a", None);
        let b = key("b", None);
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(gpu_tick(0, vec![], 0.0, 0));
        let rows = vec![gpu_row(1, &a, 90.0, 0), gpu_row(2, &b, 30.0, 0)];
        let out = agg.observe(gpu_tick(10, rows, 80.0, 0)).unwrap();
        let (va, vb) = (
            value(&out, UsageMetric::Gpu, &a.id).unwrap(),
            value(&out, UsageMetric::Gpu, &b.id).unwrap(),
        );
        assert!((va - 60.0).abs() < 1e-9 && (vb - 20.0).abs() < 1e-9);
        assert!((apps_sum(&out, UsageMetric::Gpu) - 80.0).abs() < 1e-9);
        assert_eq!(value(&out, UsageMetric::Gpu, OTHER_APP_ID), Some(0.0));
    }

    #[test]
    fn gpu_memory_sums_pids_and_scales_down_to_the_adapter_total() {
        let a = key("a", None);
        let b = key("b", None);
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(gpu_tick(0, vec![], 0.0, 0));
        let rows = vec![
            gpu_row(1, &a, 0.0, 600),
            gpu_row(2, &a, 0.0, 400),
            gpu_row(3, &b, 0.0, 500),
        ];
        let under = agg.observe(gpu_tick(10, rows.clone(), 0.0, 2000)).unwrap();
        assert_eq!(value(&under, UsageMetric::GpuMemory, &a.id), Some(1000.0));
        assert_eq!(
            value(&under, UsageMetric::GpuMemory, OTHER_APP_ID),
            Some(500.0)
        );

        let over = agg.observe(gpu_tick(20, rows, 0.0, 750)).unwrap();
        assert_eq!(value(&over, UsageMetric::GpuMemory, &a.id), Some(500.0));
        assert_eq!(value(&over, UsageMetric::GpuMemory, &b.id), Some(250.0));
        let other = value(&over, UsageMetric::GpuMemory, OTHER_APP_ID).unwrap();
        assert!(apps_sum(&over, UsageMetric::GpuMemory) + other <= 750.0 + 1e-9);
    }

    #[test]
    fn gpu_rows_are_omitted_without_a_feed() {
        let app = key("a", None);
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(tick(0, vec![row(1, &app, 0, 10)], 100));
        let out = agg
            .observe(tick(10, vec![row(1, &app, 0, 10)], 100))
            .unwrap();
        assert_eq!(app_count(&out, UsageMetric::Gpu), 0);
        assert!(value(&out, UsageMetric::Gpu, TOTAL_APP_ID).is_none());
        assert!(value(&out, UsageMetric::GpuMemory, TOTAL_APP_ID).is_none());
    }

    #[test]
    fn gpu_window_averages_the_samples_between_ticks() {
        let mut window = GpuWindow::default();
        let sample = |pct: f64, bytes: u64, util: f64, mem: u64| {
            let totals = GpuTotals {
                util_pct: Some(util),
                memory_bytes: Some(mem),
            };
            let per_pid = HashMap::from([(
                7,
                ProcessGpu {
                    gpu_pct: Some(pct),
                    memory_bytes: Some(bytes),
                },
            )]);
            (totals, per_pid)
        };
        for (totals, per_pid) in [
            sample(10.0, 100, 20.0, 1000),
            sample(20.0, 200, 40.0, 2000),
            sample(60.0, 300, 90.0, 3000),
        ] {
            window.record(totals, per_pid);
        }
        let average = window.take().unwrap();
        assert_eq!(average.totals.util_pct, Some(50.0));
        assert_eq!(average.totals.memory_bytes, Some(2000));
        let app = key("a", None);
        let mut rows = vec![row(7, &app, 0, 1), row(8, &app, 0, 1)];
        average.apply(&mut rows);
        assert_eq!(rows[0].gpu_pct, Some(30.0));
        assert_eq!(rows[0].gpu_memory_bytes, Some(200));
        assert_eq!(rows[1].gpu_pct, None);
        assert!(window.take().is_none());
    }

    #[test]
    fn gpu_window_counts_a_pid_missing_from_a_sample_as_zero() {
        let mut window = GpuWindow::default();
        let totals = GpuTotals::default();
        let present = HashMap::from([(
            3,
            ProcessGpu {
                gpu_pct: Some(30.0),
                memory_bytes: Some(300),
            },
        )]);
        window.record(totals, present);
        window.record(totals, HashMap::new());
        window.record(totals, HashMap::new());
        let average = window.take().unwrap();
        let app = key("a", None);
        let mut rows = vec![row(3, &app, 0, 1)];
        average.apply(&mut rows);
        assert_eq!(rows[0].gpu_pct, Some(10.0));
        assert_eq!(rows[0].gpu_memory_bytes, Some(100));
        assert_eq!(average.totals, GpuTotals::default());
    }

    #[test]
    fn app_ids_match_the_identity_derivation() {
        let key = AppKey::derive(
            "x",
            AppKind::Service,
            Some("C:\\Windows\\System32\\svchost.exe".into()),
            Some("Spooler".into()),
            None,
        );
        assert_eq!(
            key.id,
            AppIdentity::derive_id("C:\\Windows\\System32\\svchost.exe", Some("Spooler"), None)
        );
        let unknown = AppKey::derive("?", AppKind::App, None, None, None);
        assert_eq!(unknown.id, UNKNOWN_PROCESS_ID);
    }
}
