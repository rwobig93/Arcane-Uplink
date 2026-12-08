//! Frame pacing probe for the perf harness.
//!
//! Enabled by `UPLINK_FRAME_PROBE=<path>`, read once at startup. It observes the
//! `RedrawRequested` events of the main window through a raw event subscription
//! that never publishes a message, so measuring adds no update or view work. The
//! main window is registered with [`register_main`] at startup; without a registration
//! the first window to redraw is measured. The
//! effects scene schedules its own redraws, so redraw intervals are the cadence
//! the user sees. Intervals go into a fixed ring; a writer thread dumps a JSON
//! summary every 10 s and [`flush`] writes a last one on exit. With the variable
//! unset nothing is allocated, spawned or subscribed.
//!
//! Every window also gets a tally: redraws, the longest gap between two redraws
//! and the delay from a press in the window to its next redraw. A main window
//! whose presses wait seconds for a redraw while a widget window keeps redrawing
//! is starved of paint messages rather than busy.
//!
//! App updates and view builds are timed too ([`timed`]): many short updates per second on an
//! idle screen are an app-level frame loop, a few long ones are slow work on the UI thread.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use iced::{event, keyboard, mouse, window, Subscription};
use serde::Serialize;

/// Output path of the JSON summary; the probe is off when unset or empty.
pub const PROBE_ENV: &str = "UPLINK_FRAME_PROBE";

const RING_CAPACITY: usize = 16_384;
const WRITE_INTERVAL: Duration = Duration::from_secs(10);
/// Redraws in this long after startup are not recorded, so window creation and first layout do not skew the pacing.
const WARMUP: Duration = Duration::from_secs(10);
/// An interval longer than this multiple of the median counts as a missed frame.
const MISSED_FACTOR: f64 = 1.5;
/// A redraw gap at least this long counts as a long gap in a window's tally.
const LONG_GAP: Duration = Duration::from_secs(1);
/// Press-to-redraw delays kept per window for the percentiles (the newest ones).
const INPUT_CAPACITY: usize = 1024;
/// An update or view build at least this long counts as long; a few of them in a row are a
/// visible stall.
const LONG_WORK: Duration = Duration::from_millis(100);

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

/// Makes `id` the window whose redraws are measured; a no-op when the probe is off.
pub fn register_main(id: window::Id) {
    if let Some(probe) = global() {
        probe.set_main(id);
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

/// The app work [`timed`] measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkKind {
    /// One `update` call, which handles one message.
    Update,
    /// One window's `view` build.
    View,
}

/// Runs `work` and records how long it took; only a lookup of the probe when it is off.
pub fn timed<T>(kind: WorkKind, work: impl FnOnce() -> T) -> T {
    let Some(probe) = global() else {
        return work();
    };
    let started = Instant::now();
    let output = work();
    probe.work(kind, started, Instant::now());
    output
}

/// The window loop broadcasts a press before the redraw it causes, and this filter sees events
/// in broadcast order, so a press always pairs with a later redraw.
fn observe<M>(event: iced::Event, _status: event::Status, id: window::Id) -> Option<M> {
    let probe = global()?;
    match event {
        iced::Event::Window(window::Event::RedrawRequested(at)) => probe.record(id, at),
        iced::Event::Mouse(mouse::Event::ButtonPressed(_))
        | iced::Event::Keyboard(keyboard::Event::KeyPressed { .. }) => {
            probe.input(id, Instant::now());
        }
        _ => {}
    }
    None
}

pub struct FrameProbe {
    path: PathBuf,
    started: Instant,
    state: Mutex<Ring>,
}

struct Ring {
    /// The window whose redraws are measured: the one set by [`register_main`], or the first one
    /// seen when no window was registered.
    source: Option<window::Id>,
    last: Option<Instant>,
    micros: Vec<u32>,
    next: usize,
    frames: u64,
    max_micros: u32,
    /// One tally per window, in the order the windows first redrew or took input.
    windows: Vec<WindowTally>,
    updates: WorkTally,
    views: WorkTally,
}

impl Ring {
    fn tally(&mut self, id: window::Id) -> &mut WindowTally {
        let index = match self.windows.iter().position(|tally| tally.id == id) {
            Some(index) => index,
            None => {
                self.windows.push(WindowTally::new(id));
                self.windows.len() - 1
            }
        };
        &mut self.windows[index]
    }
}

/// Redraw and input counters of one window.
#[derive(Debug)]
struct WindowTally {
    id: window::Id,
    frames: u64,
    last: Option<Instant>,
    max_gap_micros: u32,
    long_gaps: u64,
    /// The oldest press not yet followed by a redraw of this window.
    pending_input: Option<Instant>,
    inputs: u64,
    input_micros: Vec<u32>,
    input_next: usize,
    max_input_micros: u32,
}

impl WindowTally {
    fn new(id: window::Id) -> Self {
        Self {
            id,
            frames: 0,
            last: None,
            max_gap_micros: 0,
            long_gaps: 0,
            pending_input: None,
            inputs: 0,
            input_micros: Vec::new(),
            input_next: 0,
            max_input_micros: 0,
        }
    }

    fn redraw(&mut self, at: Instant) {
        self.frames += 1;
        if let Some(previous) = self.last.replace(at) {
            let gap = at.saturating_duration_since(previous);
            self.max_gap_micros = self.max_gap_micros.max(micros_of(gap));
            if gap >= LONG_GAP {
                self.long_gaps += 1;
            }
        }
        if let Some(pressed) = self.pending_input.take() {
            let delay = micros_of(at.saturating_duration_since(pressed));
            self.max_input_micros = self.max_input_micros.max(delay);
            if self.input_micros.len() < INPUT_CAPACITY {
                self.input_micros.push(delay);
            } else {
                self.input_micros[self.input_next] = delay;
            }
            self.input_next = (self.input_next + 1) % INPUT_CAPACITY;
        }
    }

    fn input(&mut self, at: Instant) {
        self.inputs += 1;
        self.pending_input.get_or_insert(at);
    }

    fn summary(&self, main: bool, measured_seconds: f64) -> WindowSummary {
        let mut delays = self.input_micros.clone();
        delays.sort_unstable();
        let redraws_per_second = if measured_seconds > 0.0 {
            round(self.frames as f64 / measured_seconds, 2)
        } else {
            0.0
        };
        WindowSummary {
            window: self.id.to_string(),
            main,
            frames: self.frames,
            redraws_per_second,
            max_gap_ms: millis(self.max_gap_micros),
            long_gaps: self.long_gaps,
            inputs: self.inputs,
            input_to_redraw_p50_ms: millis(percentile(&delays, 50.0)),
            input_to_redraw_p95_ms: millis(percentile(&delays, 95.0)),
            input_to_redraw_max_ms: millis(self.max_input_micros),
        }
    }
}

/// Time the UI thread spent in one kind of app work.
#[derive(Debug, Default)]
struct WorkTally {
    count: u64,
    total_micros: u64,
    max_micros: u32,
    long: u64,
}

impl WorkTally {
    fn record(&mut self, took: Duration) {
        let micros = micros_of(took);
        self.count += 1;
        self.total_micros = self.total_micros.saturating_add(u64::from(micros));
        self.max_micros = self.max_micros.max(micros);
        if took >= LONG_WORK {
            self.long += 1;
        }
    }

    fn summary(&self, measured_seconds: f64) -> WorkSummary {
        let (per_second, busy_percent) = if measured_seconds > 0.0 {
            (
                round(self.count as f64 / measured_seconds, 2),
                round(self.total_micros as f64 / 1e6 / measured_seconds * 100.0, 2),
            )
        } else {
            (0.0, 0.0)
        };
        WorkSummary {
            count: self.count,
            per_second,
            busy_percent,
            max_ms: millis(self.max_micros),
            long: self.long,
        }
    }
}

fn micros_of(duration: Duration) -> u32 {
    u32::try_from(duration.as_micros()).unwrap_or(u32::MAX)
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
                windows: Vec::new(),
                updates: WorkTally::default(),
                views: WorkTally::default(),
            }),
        }
    }

    fn work(&self, kind: WorkKind, started: Instant, finished: Instant) {
        if started.saturating_duration_since(self.started) < WARMUP {
            return;
        }
        if let Ok(mut ring) = self.state.lock() {
            let tally = match kind {
                WorkKind::Update => &mut ring.updates,
                WorkKind::View => &mut ring.views,
            };
            tally.record(finished.saturating_duration_since(started));
        }
    }

    /// The source is the registered main window; without a registration it is the first window that
    /// ever redrew. Windows are registered during the warmup too, so tallies keep first-seen order.
    fn record(&self, id: window::Id, at: Instant) {
        let Ok(mut ring) = self.state.lock() else {
            return;
        };
        let source = *ring.source.get_or_insert(id);
        let tally = ring.tally(id);
        if at.saturating_duration_since(self.started) < WARMUP {
            return;
        }
        tally.redraw(at);
        if source != id {
            return;
        }
        ring.frames += 1;
        let previous = ring.last.replace(at);
        let Some(previous) = previous else {
            return;
        };
        let micros = micros_of(at.saturating_duration_since(previous));
        ring.max_micros = ring.max_micros.max(micros);
        if ring.micros.len() < RING_CAPACITY {
            ring.micros.push(micros);
        } else {
            let slot = ring.next;
            ring.micros[slot] = micros;
        }
        ring.next = (ring.next + 1) % RING_CAPACITY;
    }

    fn set_main(&self, id: window::Id) {
        if let Ok(mut ring) = self.state.lock() {
            ring.source = Some(id);
            ring.last = None;
        }
    }

    fn input(&self, id: window::Id, at: Instant) {
        if at.saturating_duration_since(self.started) < WARMUP {
            return;
        }
        if let Ok(mut ring) = self.state.lock() {
            ring.tally(id).input(at);
        }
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
        let elapsed = self.started.elapsed().as_secs_f64();
        let measured = (elapsed - WARMUP.as_secs_f64()).max(0.0);
        let (mut intervals, frames, max_micros, windows, work) = match self.state.lock() {
            Ok(ring) => {
                let windows = ring
                    .windows
                    .iter()
                    .map(|tally| tally.summary(Some(tally.id) == ring.source, measured))
                    .collect();
                let work = (ring.updates.summary(measured), ring.views.summary(measured));
                (
                    ring.micros.clone(),
                    ring.frames,
                    ring.max_micros,
                    windows,
                    work,
                )
            }
            Err(_) => (Vec::new(), 0, 0, Vec::new(), Default::default()),
        };
        let mut summary = Summary::from_intervals(&mut intervals, frames, max_micros, elapsed);
        summary.windows = windows;
        (summary.updates, summary.views) = work;
        summary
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
    /// Per-window tallies in the order the windows were first seen.
    pub windows: Vec<WindowSummary>,
    /// App updates, one per message.
    pub updates: WorkSummary,
    /// View builds, one per window per update batch.
    pub views: WorkSummary,
}

/// Time spent in one kind of app work since the warmup ended.
#[derive(Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorkSummary {
    pub count: u64,
    pub per_second: f64,
    /// Share of the measured wall time spent in this work.
    pub busy_percent: f64,
    pub max_ms: f64,
    /// Calls of at least 100 ms.
    pub long: u64,
}

/// One window's tally since the warmup ended.
#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WindowSummary {
    pub window: String,
    /// The window the top-level pacing figures describe.
    pub main: bool,
    pub frames: u64,
    pub redraws_per_second: f64,
    /// Longest interval between two redraws of this window.
    pub max_gap_ms: f64,
    /// Intervals between redraws of at least one second.
    pub long_gaps: u64,
    /// Mouse presses and key presses in this window.
    pub inputs: u64,
    /// Delay from the oldest unserved press to the window's next redraw.
    pub input_to_redraw_p50_ms: f64,
    pub input_to_redraw_p95_ms: f64,
    pub input_to_redraw_max_ms: f64,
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
            version: 3,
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
            windows: Vec::new(),
            updates: WorkSummary::default(),
            views: WorkSummary::default(),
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

    #[test]
    fn a_registered_main_window_is_the_source_even_when_a_widget_redraws_first() {
        let probe = FrameProbe::new(PathBuf::from("unused"));
        let (main, widget) = (window::Id::unique(), window::Id::unique());
        let start = probe.started + WARMUP;
        probe.record(widget, start);
        probe.set_main(main);
        probe.record(widget, start + Duration::from_millis(5));
        probe.record(main, start + Duration::from_millis(16));
        probe.record(main, start + Duration::from_millis(32));
        probe.record(widget, start + Duration::from_millis(40));

        let ring = probe.state.lock().unwrap();
        assert_eq!(ring.source, Some(main));
        assert_eq!(ring.micros, vec![16_000]);
    }

    #[test]
    fn the_registered_main_window_is_flagged_in_the_summary() {
        let probe = FrameProbe::new(PathBuf::from("unused"));
        let (main, widget) = (window::Id::unique(), window::Id::unique());
        let start = probe.started + WARMUP;
        probe.record(widget, start);
        probe.set_main(main);
        probe.record(main, start + Duration::from_millis(16));

        let summary = probe.summary();
        let flagged: Vec<String> = summary
            .windows
            .iter()
            .filter(|window| window.main)
            .map(|window| window.window.clone())
            .collect();
        assert_eq!(flagged, vec![main.to_string()]);
    }

    #[test]
    fn the_window_that_redrew_during_the_warmup_stays_the_source() {
        let probe = FrameProbe::new(PathBuf::from("unused"));
        let (main, widget) = (window::Id::unique(), window::Id::unique());
        probe.record(main, probe.started);
        let start = probe.started + WARMUP;
        probe.record(widget, start);
        probe.record(main, start + Duration::from_millis(5));
        probe.record(main, start + Duration::from_millis(21));

        let ring = probe.state.lock().unwrap();
        assert_eq!(ring.source, Some(main));
        assert_eq!(ring.micros, vec![16_000]);
        assert_eq!(ring.windows[0].id, main);
        assert_eq!(ring.windows[0].frames, 2, "warmup redraws are not counted");
    }

    #[test]
    fn every_window_tallies_its_own_redraws_and_gaps() {
        let probe = FrameProbe::new(PathBuf::from("unused"));
        let (main, widget) = (window::Id::unique(), window::Id::unique());
        let start = probe.started + WARMUP;
        probe.record(main, start);
        for step in 0..10u64 {
            probe.record(widget, start + Duration::from_millis(step * 33));
        }
        probe.record(main, start + Duration::from_millis(2_500));
        probe.record(main, start + Duration::from_millis(2_516));

        let ring = probe.state.lock().unwrap();
        let tally = |id| ring.windows.iter().find(|t| t.id == id).unwrap();
        let summary = tally(main).summary(true, 5.0);
        assert_eq!(summary.frames, 3);
        assert_eq!(summary.max_gap_ms, 2_500.0);
        assert_eq!(summary.long_gaps, 1);
        assert_eq!(summary.redraws_per_second, 0.6);
        assert!(summary.main);
        let summary = tally(widget).summary(false, 5.0);
        assert_eq!(summary.frames, 10);
        assert_eq!(summary.max_gap_ms, 33.0);
        assert_eq!(summary.long_gaps, 0);
        assert_eq!(ring.windows[0].id, main, "windows keep first-seen order");
    }

    #[test]
    fn a_press_is_timed_to_the_next_redraw_of_its_own_window() {
        let probe = FrameProbe::new(PathBuf::from("unused"));
        let (main, widget) = (window::Id::unique(), window::Id::unique());
        let start = probe.started + WARMUP;
        probe.record(main, start);
        probe.input(main, start + Duration::from_millis(100));
        probe.input(main, start + Duration::from_millis(150));
        probe.record(widget, start + Duration::from_millis(200));
        probe.record(main, start + Duration::from_millis(1_900));
        probe.record(main, start + Duration::from_millis(1_920));
        probe.input(main, start + Duration::from_millis(2_000));
        probe.record(main, start + Duration::from_millis(2_020));

        let ring = probe.state.lock().unwrap();
        let main = ring.windows.iter().find(|t| t.id == main).unwrap();
        let summary = main.summary(true, 5.0);
        assert_eq!(summary.inputs, 3);
        assert_eq!(
            main.input_micros,
            vec![1_800_000, 20_000],
            "the oldest unserved press counts and the widget's redraw does not serve it"
        );
        assert_eq!(summary.input_to_redraw_max_ms, 1_800.0);
        assert_eq!(summary.input_to_redraw_p50_ms, 20.0);
    }

    #[test]
    fn updates_and_views_are_tallied_with_their_long_calls() {
        let probe = FrameProbe::new(PathBuf::from("unused"));
        let start = probe.started + WARMUP;
        probe.work(WorkKind::Update, probe.started, probe.started + LONG_WORK);
        for step in 0..60u64 {
            let at = start + Duration::from_millis(step * 16);
            probe.work(WorkKind::Update, at, at + Duration::from_millis(4));
        }
        probe.work(WorkKind::View, start, start + Duration::from_millis(2_500));

        let ring = probe.state.lock().unwrap();
        let updates = ring.updates.summary(2.0);
        assert_eq!(updates.count, 60, "warmup work is not counted");
        assert_eq!(updates.per_second, 30.0);
        assert_eq!(updates.busy_percent, 12.0);
        assert_eq!(updates.max_ms, 4.0);
        assert_eq!(updates.long, 0);
        let views = ring.views.summary(2.0);
        assert_eq!((views.count, views.long, views.max_ms), (1, 1, 2_500.0));
    }

    #[test]
    fn presses_during_the_warmup_are_ignored() {
        let probe = FrameProbe::new(PathBuf::from("unused"));
        let id = window::Id::unique();
        probe.input(id, probe.started);
        assert!(probe.state.lock().unwrap().windows.is_empty());
    }
}
