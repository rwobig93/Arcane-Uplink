//! Windows "waiting" estimates.
//!
//! Windows has no pressure stall information, so each resource gets the closest counter-based
//! equivalent of PSI `some`, on the same 0-100 scale and 10 s / 60 s / 300 s windows:
//!
//! - CPU: the share of samples in which at least one thread was ready but had no processor
//!   (`\System\Processor Queue Length >= 1`).
//! - Memory: seconds per second spent reading pages back from disk (hard page faults x disk
//!   read time), as a percentage.
//! - Disk: the share of time the busiest physical disk had requests in flight.
//!
//! None of them has a `full` equivalent.

use uplink_proto::resources::{
    PressureDetail, PressureResource, PressureSource, PressureStats, PressureWindows,
    WindowsPressureFacts,
};

use super::pdh::{compute_disk_busy_pct, PdhQuery, WildcardCounter};
use crate::error::SourceError;

use windows::Win32::System::Performance::PDH_HCOUNTER;

/// Ready threads waiting for a processor; one queue for all processors, an instantaneous value.
pub const PROCESSOR_QUEUE_PATH: &str = r"\System\Processor Queue Length";
/// Disk reads issued to resolve hard page faults.
pub const PAGE_READS_PATH: &str = r"\Memory\Page Reads/sec";
/// Mean disk read latency in seconds.
pub const DISK_READ_LATENCY_PATH: &str = r"\PhysicalDisk(_Total)\Avg. Disk sec/Read";
pub const COMMITTED_BYTES_PATH: &str = r"\Memory\Committed Bytes";
pub const COMMIT_LIMIT_PATH: &str = r"\Memory\Commit Limit";
pub const AVAILABLE_BYTES_PATH: &str = r"\Memory\Available Bytes";
/// Share of the interval each physical disk had no request outstanding.
pub const PHYSICAL_DISK_IDLE_PATH: &str = r"\PhysicalDisk(*)\% Idle Time";

/// Shown when the queue-length counter cannot be opened.
pub const UNAVAILABLE_REASON: &str = "Windows performance counters could not be opened \
(\\System\\Processor Queue Length), so waiting estimates are unavailable.";

const WINDOW_SECS: [f64; 3] = [10.0, 60.0, 300.0];

/// Three exponentially weighted averages (10 s, 60 s, 300 s) of a 0-100 indicator. The weight
/// of a sample is `1 - exp(-dt / window)`, so the curve does not depend on the sample interval.
#[derive(Debug, Clone, Default)]
pub struct PressureWindowsTracker {
    averages: [f64; 3],
    fed: bool,
}

impl PressureWindowsTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Folds `value` (clamped to 0-100) in, `dt_secs` after the previous sample.
    pub fn update(&mut self, value: f64, dt_secs: f64) {
        let value = value.clamp(0.0, 100.0);
        let dt = dt_secs.max(0.0);
        for (average, window) in self.averages.iter_mut().zip(WINDOW_SECS) {
            let weight = 1.0 - (-dt / window).exp();
            *average += (value - *average) * weight;
        }
        self.fed = true;
    }

    /// `None` until the first [`Self::update`].
    pub fn windows(&self) -> Option<PressureWindows> {
        self.fed.then(|| PressureWindows {
            avg10: self.averages[0],
            avg60: self.averages[1],
            avg300: self.averages[2],
        })
    }
}

/// `100` when at least one thread waited for a processor, else `0`.
pub fn cpu_indicator(queue_length: Option<f64>) -> Option<f64> {
    let queue = queue_length.filter(|q| q.is_finite())?;
    Some(if queue >= 1.0 { 100.0 } else { 0.0 })
}

/// Share of time spent reading pages back from disk, clamped to 100.
pub fn memory_indicator(
    page_reads_per_sec: Option<f64>,
    read_latency_secs: Option<f64>,
) -> Option<f64> {
    let reads = page_reads_per_sec.filter(|v| v.is_finite())?;
    let latency = read_latency_secs.filter(|v| v.is_finite())?;
    Some((reads * latency * 100.0).clamp(0.0, 100.0))
}

/// The busiest physical disk and its busy percent; the `_Total` aggregate is not a disk.
pub fn disk_indicator(idle_by_instance: &[(String, f64)]) -> Option<(String, f64)> {
    idle_by_instance
        .iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case("_Total"))
        .filter_map(|(name, idle)| Some((name.clone(), compute_disk_busy_pct(*idle)?)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

/// Raw counter values of one tick; `None` where a counter has no value.
#[derive(Debug, Clone, Default)]
pub struct PressureInputs {
    pub queue_length: Option<f64>,
    pub page_reads_per_sec: Option<f64>,
    pub read_latency_secs: Option<f64>,
    pub committed_bytes: Option<f64>,
    pub commit_limit_bytes: Option<f64>,
    pub available_bytes: Option<f64>,
    pub disk_idle: Vec<(String, f64)>,
}

/// The counter side of [`WindowsPressure`], separate so a test can script it.
pub trait PressureCounters: Send {
    /// Collects the query and reads every counter.
    fn read(&mut self) -> Result<PressureInputs, SourceError>;
}

/// PDH-backed [`PressureCounters`], one query for every counter.
pub struct PdhPressureCounters {
    query: PdhQuery,
    queue: PDH_HCOUNTER,
    page_reads: Option<PDH_HCOUNTER>,
    read_latency: Option<PDH_HCOUNTER>,
    committed: Option<PDH_HCOUNTER>,
    commit_limit: Option<PDH_HCOUNTER>,
    available: Option<PDH_HCOUNTER>,
    disk_idle: Option<WildcardCounter>,
}

// Handles are opaque pointers owned by the query and only touched from the sampler's blocking
// thread (see `PdhQuery`).
unsafe impl Send for PdhPressureCounters {}

impl PdhPressureCounters {
    /// Fails only when the queue-length counter cannot be added; every other counter degrades
    /// to "no reading" for its resource.
    pub fn open() -> Result<Self, SourceError> {
        let mut query = PdhQuery::open()?;
        let queue = query.add_counter(PROCESSOR_QUEUE_PATH)?;
        let page_reads = query.add_counter(PAGE_READS_PATH).ok();
        let read_latency = query.add_counter(DISK_READ_LATENCY_PATH).ok();
        let committed = query.add_counter(COMMITTED_BYTES_PATH).ok();
        let commit_limit = query.add_counter(COMMIT_LIMIT_PATH).ok();
        let available = query.add_counter(AVAILABLE_BYTES_PATH).ok();
        let disk_idle = query.add_wildcard(PHYSICAL_DISK_IDLE_PATH).ok();
        Ok(Self {
            query,
            queue,
            page_reads,
            read_latency,
            committed,
            commit_limit,
            available,
            disk_idle,
        })
    }
}

fn value(counter: Option<PDH_HCOUNTER>) -> Option<f64> {
    PdhQuery::formatted_value(counter?).ok().flatten()
}

impl PressureCounters for PdhPressureCounters {
    fn read(&mut self) -> Result<PressureInputs, SourceError> {
        self.query.collect()?;
        let disk_idle = match &mut self.disk_idle {
            Some(counter) => counter.read().unwrap_or_default(),
            None => Vec::new(),
        };
        Ok(PressureInputs {
            queue_length: value(Some(self.queue)),
            page_reads_per_sec: value(self.page_reads),
            read_latency_secs: value(self.read_latency),
            committed_bytes: value(self.committed),
            commit_limit_bytes: value(self.commit_limit),
            available_bytes: value(self.available),
            disk_idle,
        })
    }
}

/// Turns counter readings into [`PressureStats`] with `WindowsEstimate` detail.
pub struct WindowsPressure {
    counters: Box<dyn PressureCounters>,
    cpu: PressureWindowsTracker,
    memory: PressureWindowsTracker,
    disk: PressureWindowsTracker,
    last_ts_ms: Option<i64>,
}

impl WindowsPressure {
    pub fn new(counters: Box<dyn PressureCounters>) -> Self {
        Self {
            counters,
            cpu: PressureWindowsTracker::new(),
            memory: PressureWindowsTracker::new(),
            disk: PressureWindowsTracker::new(),
            last_ts_ms: None,
        }
    }

    pub fn open() -> Result<Self, SourceError> {
        Ok(Self::new(Box::new(PdhPressureCounters::open()?)))
    }

    /// `None` on the first tick (rate counters need two collects) and when the read fails.
    pub fn sample(&mut self, ts_ms: i64, logical_cpus: u32) -> Option<PressureStats> {
        let inputs = match self.counters.read() {
            Ok(inputs) => inputs,
            Err(err) => {
                tracing::debug!(error = %err, "pressure counters failed; reporting unknown");
                return None;
            }
        };
        let previous = self.last_ts_ms.replace(ts_ms)?;
        let dt_secs = (ts_ms - previous).max(0) as f64 / 1000.0;

        let cpu = cpu_indicator(inputs.queue_length);
        let memory = memory_indicator(inputs.page_reads_per_sec, inputs.read_latency_secs);
        let disk = disk_indicator(&inputs.disk_idle);
        if let Some(v) = cpu {
            self.cpu.update(v, dt_secs);
        }
        if let Some(v) = memory {
            self.memory.update(v, dt_secs);
        }
        if let Some((_, v)) = &disk {
            self.disk.update(*v, dt_secs);
        }

        let resource = |present: bool, tracker: &PressureWindowsTracker| PressureResource {
            some: present.then(|| tracker.windows()).flatten(),
            ..PressureResource::default()
        };
        let cpu_resource = resource(cpu.is_some(), &self.cpu);
        let memory_resource = resource(memory.is_some(), &self.memory);
        let io_resource = resource(disk.is_some(), &self.disk);
        let avg10 = |r: &PressureResource| r.some.map_or(0.0, |w| w.avg10);
        let (cpu_some_avg10, memory_some_avg10, io_some_avg10) = (
            avg10(&cpu_resource),
            avg10(&memory_resource),
            avg10(&io_resource),
        );

        let bytes = |v: Option<f64>| v.filter(|b| b.is_finite() && *b >= 0.0).map(|b| b as u64);
        let facts = WindowsPressureFacts {
            processor_queue_length: inputs.queue_length,
            logical_cpus,
            page_reads_per_sec: inputs.page_reads_per_sec,
            disk_read_latency_ms: inputs.read_latency_secs.map(|s| s * 1000.0),
            commit_used_bytes: bytes(inputs.committed_bytes),
            commit_limit_bytes: bytes(inputs.commit_limit_bytes),
            available_bytes: bytes(inputs.available_bytes),
            busiest_disk: disk.as_ref().map(|(name, _)| name.clone()),
            busiest_disk_busy_pct: disk.map(|(_, busy)| busy),
        };
        Some(PressureStats {
            cpu_some_avg10,
            memory_some_avg10,
            io_some_avg10,
            detail: Some(PressureDetail {
                source: PressureSource::WindowsEstimate,
                cpu: cpu_resource,
                memory: memory_resource,
                io: io_resource,
                windows: Some(facts),
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    #[test]
    fn tracker_constant_input_follows_the_time_constants() {
        let mut tracker = PressureWindowsTracker::new();
        for _ in 0..40 {
            tracker.update(100.0, 0.25);
        }
        let ten = tracker.windows().unwrap();
        assert!((ten.avg10 - 63.2).abs() < 0.5, "{}", ten.avg10);
        for _ in 0..200 {
            tracker.update(100.0, 0.25);
        }
        assert!(tracker.windows().unwrap().avg10 > 99.0);
    }

    #[test]
    fn tracker_is_independent_of_the_sample_interval() {
        let mut fine = PressureWindowsTracker::new();
        let mut coarse = PressureWindowsTracker::new();
        for _ in 0..240 {
            fine.update(100.0, 0.25);
        }
        for _ in 0..60 {
            coarse.update(100.0, 1.0);
        }
        let (a, b) = (fine.windows().unwrap(), coarse.windows().unwrap());
        assert!((a.avg10 - b.avg10).abs() < 0.5);
        assert!((a.avg60 - b.avg60).abs() < 0.5);
        assert!((a.avg300 - b.avg300).abs() < 0.5);
    }

    #[test]
    fn tracker_has_no_windows_before_the_first_sample() {
        assert!(PressureWindowsTracker::new().windows().is_none());
    }

    #[test]
    fn cpu_indicator_is_the_share_of_samples_with_a_waiting_thread() {
        assert_eq!(cpu_indicator(Some(0.0)), Some(0.0));
        assert_eq!(cpu_indicator(Some(1.0)), Some(100.0));
        assert_eq!(cpu_indicator(Some(7.0)), Some(100.0));
        assert_eq!(cpu_indicator(None), None);
    }

    #[test]
    fn memory_indicator_is_read_seconds_per_second() {
        let value = memory_indicator(Some(50.0), Some(0.004)).unwrap();
        assert!((value - 20.0).abs() < 1e-9);
        assert_eq!(memory_indicator(Some(5000.0), Some(0.5)), Some(100.0));
        assert_eq!(memory_indicator(Some(50.0), None), None);
        assert_eq!(memory_indicator(None, Some(0.004)), None);
    }

    #[test]
    fn disk_indicator_picks_the_busiest_disk_and_ignores_total() {
        let idle = vec![
            ("_Total".to_owned(), 1.0),
            ("0 C:".to_owned(), 90.0),
            ("1 D:".to_owned(), 40.0),
        ];
        assert_eq!(disk_indicator(&idle), Some(("1 D:".to_owned(), 60.0)));
        assert_eq!(disk_indicator(&[("_Total".to_owned(), 0.0)]), None);
        assert_eq!(disk_indicator(&[]), None);
    }

    struct ScriptedCounters(VecDeque<PressureInputs>);

    impl PressureCounters for ScriptedCounters {
        fn read(&mut self) -> Result<PressureInputs, SourceError> {
            Ok(self.0.pop_front().unwrap_or_default())
        }
    }

    #[test]
    fn first_tick_is_unknown_and_later_ticks_carry_the_estimate_detail() {
        let busy = PressureInputs {
            queue_length: Some(3.0),
            page_reads_per_sec: Some(50.0),
            read_latency_secs: Some(0.004),
            committed_bytes: Some(4096.0),
            commit_limit_bytes: Some(8192.0),
            available_bytes: Some(1024.0),
            disk_idle: vec![("0 C:".to_owned(), 25.0)],
        };
        let mut pressure =
            WindowsPressure::new(Box::new(ScriptedCounters(vec![busy.clone(), busy].into())));
        assert!(pressure.sample(1_000, 8).is_none());
        let stats = pressure.sample(2_000, 8).expect("second tick has values");
        assert!(stats.cpu_some_avg10 > 0.0);
        let detail = stats.detail.expect("detail");
        assert_eq!(detail.source, PressureSource::WindowsEstimate);
        assert!(detail.cpu.some.is_some());
        assert!(detail.cpu.full.is_none());
        let facts = detail.windows.expect("facts");
        assert_eq!(facts.logical_cpus, 8);
        assert_eq!(facts.processor_queue_length, Some(3.0));
        assert_eq!(facts.commit_limit_bytes, Some(8192));
        assert_eq!(facts.busiest_disk.as_deref(), Some("0 C:"));
        assert!((facts.disk_read_latency_ms.unwrap() - 4.0).abs() < 1e-9);
    }

    #[test]
    fn a_resource_without_counters_reports_no_some_reading() {
        let only_cpu = PressureInputs {
            queue_length: Some(0.0),
            ..PressureInputs::default()
        };
        let mut pressure = WindowsPressure::new(Box::new(ScriptedCounters(
            vec![only_cpu.clone(), only_cpu].into(),
        )));
        pressure.sample(1_000, 4);
        let detail = pressure.sample(2_000, 4).unwrap().detail.unwrap();
        assert!(detail.cpu.some.is_some());
        assert!(detail.memory.some.is_none());
        assert!(detail.io.some.is_none());
    }
}
