//! History mode of the map: the timeline cursor, the snapshot it selects and the bar series.
//! Nothing here queries; methods return the requests the caller runs, so at most one snapshot
//! request is outstanding and a stale reply is recognised by its generation.

use std::fmt;

use uplink_proto::network::FlowStat;
use uplink_proto::network::{MapActivity, MapSnapshot, MAP_SNAPSHOT_LIMIT};
use uplink_proto::query::TimeRange;

use crate::features::network::client::Failure;
use crate::kit::time_scrubber::{
    ScrubBucket, ScrubPosition, ScrubSeries, ScrubSpan, ScrubberState, STEP_MS,
};
use crate::motion::MotionClock;

/// Endpoints a snapshot asks for.
pub const SNAPSHOT_LIMIT: u32 = MAP_SNAPSHOT_LIMIT;
/// Columns the bar series is requested at.
const SERIES_POINTS: u32 = 240;
/// Bounds assumed until the agent reports how far back its history reaches.
const DEFAULT_REACH_MS: i64 = ScrubSpan::ALL[0].duration_ms();

/// How much traffic before the cursor one snapshot covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotWindow {
    OneMinute,
    FiveMinutes,
    FifteenMinutes,
    OneHour,
}

impl SnapshotWindow {
    pub const ALL: [Self; 4] = [
        Self::OneMinute,
        Self::FiveMinutes,
        Self::FifteenMinutes,
        Self::OneHour,
    ];

    pub const fn minutes(self) -> u32 {
        match self {
            Self::OneMinute => 1,
            Self::FiveMinutes => 5,
            Self::FifteenMinutes => 15,
            Self::OneHour => 60,
        }
    }

    pub const fn duration_ms(self) -> u32 {
        self.minutes() * 60_000
    }

    /// Lower-case phrase for running text.
    pub fn phrase(self) -> String {
        match self.minutes() {
            1 => "last minute".to_owned(),
            60 => "last hour".to_owned(),
            minutes => format!("last {minutes} minutes"),
        }
    }
}

impl fmt::Display for SnapshotWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.minutes() {
            1 => f.write_str("Last minute"),
            60 => f.write_str("Last hour"),
            minutes => write!(f, "Last {minutes} minutes"),
        }
    }
}

/// State of the snapshot behind the historical map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Loading,
    Failed(String),
}

/// A snapshot to fetch; `generation` comes back with the reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotRequest {
    pub generation: u64,
    pub at_unix_ms: i64,
    pub window_ms: u32,
}

/// A bar series to fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeriesRequest {
    pub generation: u64,
    pub span: ScrubSpan,
    pub aligned_end_ms: i64,
    pub range: TimeRange,
    pub max_points: u32,
}

#[derive(Debug)]
struct CachedSeries {
    span: ScrubSpan,
    aligned_end_ms: i64,
    scrub: ScrubSeries,
}

/// Start of the minute containing `ms`.
pub fn aligned(ms: i64) -> i64 {
    ms.div_euclid(STEP_MS) * STEP_MS
}

#[derive(Debug)]
pub struct MapHistory {
    scrubber: ScrubberState,
    window: SnapshotWindow,
    snapshot: Option<MapSnapshot>,
    phase: Phase,
    /// Newest snapshot request whose result still counts.
    generation: u64,
    /// The request on the wire, which may no longer count.
    in_flight: Option<u64>,
    /// Latest target that arrived while a request was out; sent when it returns.
    pending: Option<i64>,
    /// Invalidates delayed commits after stepping.
    settle: u64,
    oldest_ms: Option<i64>,
    series: Vec<CachedSeries>,
    series_generation: u64,
    series_requested: Option<(ScrubSpan, i64)>,
}

impl Default for MapHistory {
    fn default() -> Self {
        Self {
            scrubber: ScrubberState::new(ScrubSpan::Hour),
            window: SnapshotWindow::FiveMinutes,
            snapshot: None,
            phase: Phase::Idle,
            generation: 0,
            in_flight: None,
            pending: None,
            settle: 0,
            oldest_ms: None,
            series: Vec::new(),
            series_generation: 0,
            series_requested: None,
        }
    }
}

impl MapHistory {
    pub fn scrubber(&self) -> &ScrubberState {
        &self.scrubber
    }

    pub fn window(&self) -> SnapshotWindow {
        self.window
    }

    pub fn snapshot(&self) -> Option<&MapSnapshot> {
        self.snapshot.as_ref()
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn oldest_ms(&self) -> Option<i64> {
        self.oldest_ms
    }

    pub fn is_live(&self) -> bool {
        self.scrubber.is_live()
    }

    /// The flows to plot: `live` while live, else the loaded snapshot (none before it lands).
    pub fn flows<'a>(&'a self, live: &'a [FlowStat]) -> &'a [FlowStat] {
        if self.is_live() {
            return live;
        }
        self.snapshot.as_ref().map_or(&[], |s| s.flows.as_slice())
    }

    /// Keeps the bar's range current: the newest whole minute, back to the oldest stored data.
    pub fn refresh_bounds(&mut self, now_ms: i64) {
        let end = aligned(now_ms);
        let start = self.oldest_ms.unwrap_or(end - DEFAULT_REACH_MS);
        self.scrubber.set_bounds(start, end);
    }

    pub fn drag(&mut self, ms: i64) {
        self.scrubber.drag_to(ms);
    }

    /// Moves by whole minutes; the returned token identifies the commit to run once stepping
    /// pauses.
    pub fn step(&mut self, delta: i32) -> u64 {
        self.scrubber.step(delta);
        self.settle += 1;
        self.settle
    }

    pub fn settled(&self, token: u64) -> bool {
        token == self.settle
    }

    /// Loads the snapshot for where the cursor rests, or drops back to live when it rests at
    /// the newest moment.
    pub fn commit(&mut self) -> Option<SnapshotRequest> {
        self.settle += 1;
        match self.scrubber.position() {
            ScrubPosition::Live => {
                self.go_live();
                None
            }
            ScrubPosition::At(ms) => self.request(ms),
        }
    }

    pub fn set_window(&mut self, window: SnapshotWindow) -> Option<SnapshotRequest> {
        self.window = window;
        match self.scrubber.position() {
            ScrubPosition::Live => None,
            ScrubPosition::At(ms) => self.request(ms),
        }
    }

    pub fn retry(&mut self) -> Option<SnapshotRequest> {
        match self.scrubber.position() {
            ScrubPosition::Live => None,
            ScrubPosition::At(ms) => self.request(ms),
        }
    }

    /// Returns to the live map at once; a reply still on its way is discarded.
    pub fn go_live(&mut self) {
        self.scrubber.go_live();
        self.settle += 1;
        self.generation += 1;
        self.pending = None;
        self.snapshot = None;
        self.phase = Phase::Idle;
    }

    fn request(&mut self, at_unix_ms: i64) -> Option<SnapshotRequest> {
        self.phase = Phase::Loading;
        if self.in_flight.is_some() {
            self.pending = Some(at_unix_ms);
            return None;
        }
        self.pending = None;
        self.generation += 1;
        self.in_flight = Some(self.generation);
        Some(SnapshotRequest {
            generation: self.generation,
            at_unix_ms,
            window_ms: self.window.duration_ms(),
        })
    }

    /// Applies a reply and returns the follow-up request when the cursor moved meanwhile. The
    /// previous snapshot stays visible while a new one loads or fails.
    pub fn on_loaded(
        &mut self,
        generation: u64,
        result: Result<MapSnapshot, Failure>,
    ) -> Option<SnapshotRequest> {
        if self.in_flight == Some(generation) {
            self.in_flight = None;
        }
        if generation == self.generation && !self.is_live() {
            match result {
                Ok(snapshot) => {
                    if snapshot.oldest_unix_ms.is_some() {
                        self.oldest_ms = snapshot.oldest_unix_ms;
                    }
                    self.snapshot = Some(snapshot);
                    self.phase = Phase::Idle;
                }
                Err(failure) => self.phase = Phase::Failed(failure.message()),
            }
        }
        let next = self.pending.take()?;
        self.request(next)
    }

    /// The bar series to fetch for the shown span, unless it is cached for this minute or was
    /// already asked for.
    pub fn series_request(&mut self, now_ms: i64) -> Option<SeriesRequest> {
        let span = self.scrubber.span();
        let end = aligned(now_ms);
        let fresh = self
            .series
            .iter()
            .any(|c| c.span == span && c.aligned_end_ms == end);
        if fresh || self.series_requested == Some((span, end)) {
            return None;
        }
        self.series_requested = Some((span, end));
        self.series_generation += 1;
        Some(SeriesRequest {
            generation: self.series_generation,
            span,
            aligned_end_ms: end,
            range: TimeRange::new(end - span.duration_ms(), end),
            max_points: SERIES_POINTS,
        })
    }

    /// Switches the bar to `span`, showing its cached series at once.
    pub fn set_span(
        &mut self,
        span: ScrubSpan,
        now_ms: i64,
        clock: &MotionClock,
    ) -> Option<SeriesRequest> {
        self.scrubber.set_span(span);
        let cached = self
            .series
            .iter()
            .find(|c| c.span == span)
            .map(|c| c.scrub.clone());
        self.scrubber.set_series(cached, clock);
        self.series_request(now_ms)
    }

    /// Stores a series reply; a failure or a superseded reply leaves the bar as it is.
    pub fn on_series(
        &mut self,
        request: &SeriesRequest,
        result: Result<MapActivity, Failure>,
        clock: &MotionClock,
    ) {
        if request.generation != self.series_generation {
            return;
        }
        let Ok(activity) = result else { return };
        if activity.oldest_unix_ms.is_some() {
            self.oldest_ms = activity.oldest_unix_ms;
        }
        let scrub = scrub_series(&activity, request.range.start_unix_ms);
        self.series.retain(|c| c.span != request.span);
        if self.scrubber.span() == request.span {
            self.scrubber.set_series(Some(scrub.clone()), clock);
        }
        self.series.push(CachedSeries {
            span: request.span,
            aligned_end_ms: request.aligned_end_ms,
            scrub,
        });
    }

    #[cfg(test)]
    pub(crate) fn pin_for_test(&mut self, now_ms: i64, at_ms: i64, flows: Vec<FlowStat>) {
        self.refresh_bounds(now_ms);
        self.drag(at_ms);
        let request = self.commit().expect("a request");
        self.on_loaded(
            request.generation,
            Ok(MapSnapshot {
                at_unix_ms: at_ms,
                window_ms: request.window_ms,
                total_endpoints: u32::try_from(flows.len()).unwrap_or(u32::MAX),
                flows,
                truncated: false,
                oldest_unix_ms: None,
            }),
        );
    }
}

fn scrub_series(activity: &MapActivity, range_start: i64) -> ScrubSeries {
    ScrubSeries {
        bucket_ms: i64::from(activity.bucket_ms).max(1),
        start_unix_ms: activity
            .points
            .first()
            .map_or(range_start, |p| p.bucket_start_unix_ms),
        buckets: activity
            .points
            .iter()
            .map(|p| ScrubBucket {
                bytes: p.bytes.map(|b| b as f32),
                entries: p.entries,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::ActivityPoint;

    use super::*;

    const NOW: i64 = 1_800_000_000_000 - 1_800_000_000_000 % 86_400_000 + 14 * 3_600_000;

    fn clock() -> MotionClock {
        MotionClock::new(std::time::Instant::now(), true)
    }

    fn snapshot(at: i64, oldest: Option<i64>) -> MapSnapshot {
        MapSnapshot {
            at_unix_ms: at,
            window_ms: 300_000,
            flows: Vec::new(),
            total_endpoints: 0,
            truncated: false,
            oldest_unix_ms: oldest,
        }
    }

    fn history() -> MapHistory {
        let mut h = MapHistory::default();
        h.refresh_bounds(NOW);
        h
    }

    fn commit_at(h: &mut MapHistory, minutes_back: i64) -> Option<SnapshotRequest> {
        h.drag(NOW - minutes_back * STEP_MS);
        h.commit()
    }

    #[test]
    fn a_commit_asks_for_the_cursor_time_and_the_window() {
        let mut h = history();
        let request = commit_at(&mut h, 10).expect("request");
        assert_eq!(request.at_unix_ms, NOW - 10 * STEP_MS);
        assert_eq!(request.window_ms, 300_000);
        assert_eq!(h.phase(), &Phase::Loading);
    }

    #[test]
    fn a_stale_generation_is_ignored() {
        let mut h = history();
        let first = commit_at(&mut h, 10).expect("request");
        assert!(commit_at(&mut h, 20).is_none(), "queued behind the first");
        let next = h
            .on_loaded(first.generation, Ok(snapshot(first.at_unix_ms, None)))
            .expect("follow-up");
        assert_ne!(next.generation, first.generation);

        h.on_loaded(first.generation, Ok(snapshot(1, None)));
        assert_eq!(
            h.snapshot().map(|s| s.at_unix_ms),
            Some(first.at_unix_ms),
            "a reply of an older generation does not replace the snapshot"
        );
    }

    #[test]
    fn go_live_discards_the_reply_in_flight() {
        let mut h = history();
        let request = commit_at(&mut h, 10).expect("request");
        h.go_live();
        assert!(h.is_live());
        assert!(h
            .on_loaded(request.generation, Ok(snapshot(1, None)))
            .is_none());
        assert!(h.snapshot().is_none());
        assert_eq!(h.phase(), &Phase::Idle);
    }

    #[test]
    fn a_commit_while_loading_queues_exactly_one_follow_up() {
        let mut h = history();
        let first = commit_at(&mut h, 10).expect("request");
        for back in [12, 14, 16, 18] {
            assert!(commit_at(&mut h, back).is_none());
        }
        let next = h
            .on_loaded(first.generation, Ok(snapshot(first.at_unix_ms, None)))
            .expect("one follow-up");
        assert_eq!(
            next.at_unix_ms,
            NOW - 18 * STEP_MS,
            "the latest target wins"
        );
        assert!(h
            .on_loaded(next.generation, Ok(snapshot(next.at_unix_ms, None)))
            .is_none());
        assert_eq!(h.phase(), &Phase::Idle);
    }

    #[test]
    fn going_live_then_scrubbing_waits_for_the_old_reply() {
        let mut h = history();
        let first = commit_at(&mut h, 10).expect("request");
        h.go_live();
        assert!(commit_at(&mut h, 5).is_none(), "one request on the wire");
        let next = h
            .on_loaded(first.generation, Ok(snapshot(1, None)))
            .expect("queued target");
        assert_eq!(next.at_unix_ms, NOW - 5 * STEP_MS);
        assert!(h.snapshot().is_none());
    }

    #[test]
    fn flows_follow_the_mode() {
        let mut h = history();
        let live = [crate::features::network::map::located_flow(
            "1.1.1.1", 1.0, 2.0,
        )];
        assert_eq!(h.flows(&live).len(), 1);
        h.pin_for_test(NOW, NOW - 5 * STEP_MS, Vec::new());
        assert!(h.flows(&live).is_empty(), "the snapshot, not the live feed");
        h.go_live();
        assert_eq!(h.flows(&live).len(), 1);
    }

    #[test]
    fn the_previous_snapshot_stays_while_the_next_loads_or_fails() {
        let mut h = history();
        let first = commit_at(&mut h, 10).expect("request");
        h.on_loaded(first.generation, Ok(snapshot(first.at_unix_ms, None)));
        let second = commit_at(&mut h, 20).expect("request");
        assert_eq!(h.phase(), &Phase::Loading);
        assert!(h.snapshot().is_some());
        h.on_loaded(second.generation, Err(Failure::NotConnected));
        assert!(matches!(h.phase(), Phase::Failed(_)));
        assert!(h.snapshot().is_some());
        assert!(h.retry().is_some());
    }

    #[test]
    fn bounds_reach_back_to_the_oldest_stored_data() {
        let mut h = MapHistory::default();
        h.refresh_bounds(NOW);
        assert_eq!(h.scrubber().window().0, NOW - 3_600_000);
        let oldest = NOW - 30 * STEP_MS;
        let request = commit_at(&mut h, 10).expect("request");
        h.on_loaded(
            request.generation,
            Ok(snapshot(request.at_unix_ms, Some(oldest))),
        );
        h.refresh_bounds(NOW + 5_000);
        assert_eq!(h.oldest_ms(), Some(oldest));
        assert_eq!(h.scrubber().window(), (oldest, NOW));
    }

    #[test]
    fn stepping_commits_only_when_it_settles() {
        let mut h = history();
        let first = h.step(-1);
        let second = h.step(-1);
        assert!(!h.settled(first));
        assert!(h.settled(second));
        assert!(h.commit().is_some());
        assert!(!h.settled(second), "a commit invalidates the delayed one");
    }

    fn activity(oldest: Option<i64>) -> MapActivity {
        MapActivity {
            bucket_ms: 60_000,
            points: vec![ActivityPoint {
                bucket_start_unix_ms: NOW - 60_000,
                bytes: Some(10),
                entries: 3,
            }],
            oldest_unix_ms: oldest,
        }
    }

    #[test]
    fn the_series_is_requested_once_per_span_and_minute() {
        let mut h = history();
        let clock = clock();
        let request = h.series_request(NOW + 5_000).expect("first request");
        assert_eq!(request.range.end_unix_ms, NOW);
        assert!(h.series_request(NOW + 20_000).is_none(), "already asked");
        h.on_series(&request, Ok(activity(None)), &clock);
        assert!(
            h.series_request(NOW + 30_000).is_none(),
            "cached this minute"
        );
        assert!(h.scrubber().series().is_some());

        let refresh = h.series_request(NOW + STEP_MS).expect("next minute");
        assert_eq!(refresh.aligned_end_ms, NOW + STEP_MS);
    }

    #[test]
    fn switching_spans_reuses_the_cache_and_a_stale_reply_is_dropped() {
        let mut h = history();
        let clock = clock();
        let hour = h.series_request(NOW).expect("request");
        h.on_series(&hour, Ok(activity(None)), &clock);

        let day = h
            .set_span(ScrubSpan::Day, NOW, &clock)
            .expect("day request");
        assert!(
            h.scrubber().series().is_none(),
            "nothing cached for the day yet"
        );
        let back = h.set_span(ScrubSpan::Hour, NOW, &clock);
        assert!(back.is_none(), "the hour is cached for this minute");
        assert!(h.scrubber().series().is_some());

        h.on_series(&day, Ok(activity(None)), &clock);
        assert_eq!(h.scrubber().span(), ScrubSpan::Hour);
        assert_eq!(h.scrubber().series().map(|s| s.buckets.len()), Some(1));
    }

    #[test]
    fn a_series_failure_leaves_the_bar_flat_and_snapshots_unaffected() {
        let mut h = history();
        let clock = clock();
        let request = h.series_request(NOW).expect("request");
        h.on_series(&request, Err(Failure::NotConnected), &clock);
        assert!(h.scrubber().series().is_none());
        assert!(
            h.series_request(NOW).is_none(),
            "no retry within the minute"
        );

        let snapshot_request = commit_at(&mut h, 5).expect("request");
        assert!(h
            .on_loaded(snapshot_request.generation, Ok(snapshot(1, None)))
            .is_none());
        assert_eq!(h.phase(), &Phase::Idle);
    }
}
