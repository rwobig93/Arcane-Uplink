//! Frame pacing probe for the perf harness.
//!
//! Enabled by `UPLINK_FRAME_PROBE=<path>`, read once at startup. It observes the
//! `RedrawRequested` events of the main window through a raw event subscription
//! that never publishes a message, so measuring adds no update or view work. The
//! effects scene schedules its own redraws, so redraw intervals are the cadence
//! the user sees. Intervals go into a fixed ring; a writer thread dumps a JSON
//! summary every 10 s and [`flush`] writes a last one on exit. With the variable
//! unset nothing is allocated, spawned or subscribed.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use iced::{event, window, Subscription};
use serde::Serialize;

/// Output path of the JSON summary; the probe is off when unset or empty.
pub const PROBE_ENV: &str = "UPLINK_FRAME_PROBE";

const RING_CAPACITY: usize = 16_384;
const WRITE_INTERVAL: Duration = Duration::from_secs(10);
/// Redraws in this long after startup are not recorded, so window creation and first layout do not skew the pacing.
const WARMUP: Duration = Duration::from_secs(10);
/// An interval longer than this multiple of the median counts as a missed frame.
const MISSED_FACTOR: f64 = 1.5;

static PROBE: OnceLock<Option<FrameProbe>> = OnceLock::new();

/// The process-wide probe, or `None` when [`PROBE_ENV`] was unset at first use.
pub fn global() -> Option<&'static FrameProbe> {
    PROBE
        .get_or_init(|| {
            std::env::var_os(PROBE_ENV)
                .filter(|path| !path.is_empty())
                .map(|path| FrameProbe::new(PathBuf::from(path)))
        })
        .as_ref()
}

/// Reads the environment and starts the periodic writer; call once at startup.
pub fn start() {
    if let Some(probe) = global() {
        probe.spawn_writer();
    }
}

/// Writes the final summary; a no-op when the probe is off.
pub fn flush() {
    if let Some(probe) = global() {
        probe.write();
    }
}

/// Observes redraws without producing messages; `Subscription::none` when the probe is off.
pub fn subscription<M: Send + 'static>() -> Subscription<M> {
    if global().is_none() {
        return Subscription::none();
    }
    event::listen_raw(observe::<M>)
}

fn observe<M>(event: iced::Event, _status: event::Status, id: window::Id) -> Option<M> {
    if let iced::Event::Window(window::Event::RedrawRequested(at)) = event {
        if let Some(probe) = global() {
            probe.record(id, at);
        }
    }
    None
}

pub struct FrameProbe {
    path: PathBuf,
    started: Instant,
    state: Mutex<Ring>,
}

struct Ring {
    /// The window whose redraws are measured: the first one seen, which is the main window.
    source: Option<window::Id>,
    last: Option<Instant>,
    micros: Vec<u32>,
    next: usize,
    frames: u64,
    max_micros: u32,
}

impl FrameProbe {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            started: Instant::now(),
            state: Mutex::new(Ring {
                source: None,
                last: None,
                micros: Vec::with_capacity(RING_CAPACITY),
                next: 0,
                frames: 0,
                max_micros: 0,
            }),
        }
    }

    fn record(&self, id: window::Id, at: Instant) {
        if at.saturating_duration_since(self.started) < WARMUP {
            return;
        }
        let Ok(mut ring) = self.state.lock() else {
            return;
        };
        if *ring.source.get_or_insert(id) != id {
            return;
        }
        ring.frames += 1;
        let previous = ring.last.replace(at);
        let Some(previous) = previous else {
            return;
        };
        let micros =
            u32::try_from(at.saturating_duration_since(previous).as_micros()).unwrap_or(u32::MAX);
        ring.max_micros = ring.max_micros.max(micros);
        if ring.micros.len() < RING_CAPACITY {
            ring.micros.push(micros);
        } else {
            let slot = ring.next;
            ring.micros[slot] = micros;
        }
        ring.next = (ring.next + 1) % RING_CAPACITY;
    }

    fn spawn_writer(&'static self) {
        let spawned = std::thread::Builder::new()
            .name("uplink-frame-probe".into())
            .spawn(move || loop {
                std::thread::sleep(WRITE_INTERVAL);
                self.write();
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "frame probe writer did not start");
        }
    }

    fn summary(&self) -> Summary {
        let (mut intervals, frames, max_micros) = match self.state.lock() {
            Ok(ring) => (ring.micros.clone(), ring.frames, ring.max_micros),
            Err(_) => (Vec::new(), 0, 0),
        };
        Summary::from_intervals(
            &mut intervals,
            frames,
            max_micros,
            self.started.elapsed().as_secs_f64(),
        )
    }

    fn write(&self) {
        let Ok(json) = serde_json::to_vec_pretty(&self.summary()) else {
            return;
        };
        let staged = self.path.with_extension("tmp");
        let written =
            std::fs::write(&staged, json).and_then(|()| std::fs::rename(&staged, &self.path));
        if let Err(error) = written {
            tracing::warn!(%error, path = %self.path.display(), "frame probe write failed");
        }
    }
}

/// The JSON written to the probe path; field names are read by `scripts/perf/Measure-FramePacing.ps1`.
#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub version: u32,
    pub elapsed_seconds: f64,
    /// Seconds since the warmup ended; the span the other fields cover.
    pub measured_seconds: f64,
    /// Redraws observed since the warmup ended.
    pub frames: u64,
    /// Intervals the percentiles and the missed count are computed over (the newest ring entries).
    pub intervals_sampled: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    /// Longest interval since the warmup ended.
    pub max_ms: f64,
    /// Sampled intervals longer than 1.5 times the median.
    pub missed_frames: usize,
}

impl Summary {
    fn from_intervals(
        intervals: &mut [u32],
        frames: u64,
        max_micros: u32,
        elapsed_seconds: f64,
    ) -> Self {
        intervals.sort_unstable();
        let p50 = percentile(intervals, 50.0);
        let missed_over = f64::from(p50) * MISSED_FACTOR;
        Self {
            version: 1,
            elapsed_seconds: round(elapsed_seconds, 2),
            measured_seconds: round((elapsed_seconds - WARMUP.as_secs_f64()).max(0.0), 2),
            frames,
            intervals_sampled: intervals.len(),
            p50_ms: millis(p50),
            p95_ms: millis(percentile(intervals, 95.0)),
            p99_ms: millis(percentile(intervals, 99.0)),
            max_ms: millis(max_micros),
            missed_frames: intervals
                .iter()
                .filter(|&&micros| f64::from(micros) > missed_over)
                .count(),
        }
    }
}

/// Nearest-rank percentile of an ascending slice; 0 when empty.
fn percentile(sorted: &[u32], percent: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((percent / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn millis(micros: u32) -> f64 {
    round(f64::from(micros) / 1000.0, 3)
}

fn round(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (value * scale).round() / scale
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_nearest_rank() {
        let sorted: Vec<u32> = (1..=100).collect();
        assert_eq!(percentile(&sorted, 50.0), 50);
        assert_eq!(percentile(&sorted, 95.0), 95);
        assert_eq!(percentile(&sorted, 99.0), 99);
        assert_eq!(percentile(&[], 50.0), 0);
    }

    #[test]
    fn a_frame_over_one_and_a_half_medians_is_missed() {
        let mut intervals = vec![16_000, 16_000, 16_000, 16_000, 24_001, 40_000];
        let summary = Summary::from_intervals(&mut intervals, 7, 40_000, 13.0);
        assert_eq!(summary.p50_ms, 16.0);
        assert_eq!(summary.missed_frames, 2);
        assert_eq!(summary.max_ms, 40.0);
        assert_eq!(summary.intervals_sampled, 6);
        assert_eq!(summary.measured_seconds, 3.0);
    }

    #[test]
    fn the_ring_keeps_only_the_newest_intervals() {
        let probe = FrameProbe::new(PathBuf::from("unused"));
        let id = window::Id::unique();
        let start = probe.started + WARMUP;
        for step in 0..(RING_CAPACITY as u32 + 10) {
            probe.record(id, start + Duration::from_millis(u64::from(step) * 10));
        }
        let ring = probe.state.lock().unwrap();
        assert_eq!(ring.micros.len(), RING_CAPACITY);
        assert_eq!(ring.frames, RING_CAPACITY as u64 + 10);
    }

    #[test]
    fn only_the_first_window_is_measured() {
        let probe = FrameProbe::new(PathBuf::from("unused"));
        let (main, other) = (window::Id::unique(), window::Id::unique());
        let start = probe.started + WARMUP;
        probe.record(main, start);
        probe.record(other, start + Duration::from_millis(1));
        probe.record(main, start + Duration::from_millis(16));
        let ring = probe.state.lock().unwrap();
        assert_eq!(ring.frames, 2);
        assert_eq!(ring.micros, vec![16_000]);
    }
}
