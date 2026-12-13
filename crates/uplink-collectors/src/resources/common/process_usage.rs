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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessUsageRow {
    pub pid: u32,
    pub start_time_ticks: u64,
    pub app: Arc<AppKey>,
    pub cpu_time_ns: u64,
    pub memory_bytes: u64,
    pub io_read_bytes: Option<u64>,
    pub io_write_bytes: Option<u64>,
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessUsageTick {
    pub ts_unix_ms: UnixMs,
    pub logical_cpus: u32,
    pub rows: Vec<ProcessUsageRow>,
    pub memory_used_bytes: u64,
    pub io_scope: ProcessIoScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UsageMetric {
    /// Percent of the whole machine.
    Cpu,
    /// Bytes resident.
    Memory,
    /// Bytes per second read plus written.
    Io,
}

impl UsageMetric {
    pub const ALL: [Self; 3] = [Self::Cpu, Self::Memory, Self::Io];

    /// Stable id persisted by the store.
    pub fn id(self) -> i64 {
        match self {
            Self::Cpu => 0,
            Self::Memory => 1,
            Self::Io => 2,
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
            for row in &rows {
                memory.add(&row.app, row.memory_bytes as f64);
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
        }
    }

    fn tick(ts_secs: i64, rows: Vec<ProcessUsageRow>, memory_used: u64) -> ProcessUsageTick {
        ProcessUsageTick {
            ts_unix_ms: ts_secs * 1000,
            logical_cpus: 8,
            rows,
            memory_used_bytes: memory_used,
            io_scope: ProcessIoScope::AllIo,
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
                    r
                })
                .collect::<Vec<_>>()
        };
        let mut agg = ProcessUsageAggregator::new();
        agg.observe(tick(0, build(0, 0), 100_000));
        let out = agg.observe(tick(10, build(1, 1000), 100_000)).unwrap();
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
