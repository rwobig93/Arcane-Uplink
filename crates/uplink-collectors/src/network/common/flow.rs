//! Flow aggregation: raw per-event observations from ETW/eBPF (or periodic
//! connection-table polls) folded into per-flow counters.

use std::borrow::Borrow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::net::IpAddr;

use uplink_core::identity::{ProcessKey, UNKNOWN_PROCESS_ID};
use uplink_proto::network::{Direction, Transport};
use uplink_proto::query::UnixMs;

/// Identity of one aggregated flow. Local ports are deliberately excluded to
/// bound cardinality (ephemeral ports would explode the key space).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FlowKey {
    /// `(pid, start time)` so PID reuse never merges two processes.
    pub process: ProcessKey,
    pub transport: Transport,
    pub direction: Direction,
    pub remote_ip: IpAddr,
    pub remote_port: u16,
}

/// What one observation contributes to a flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowActivity {
    Sent {
        bytes: u64,
    },
    Received {
        bytes: u64,
    },
    /// Connect/accept (counts one connection).
    Connected,
    /// Endpoint seen without byte counts (degraded table polls).
    Seen,
    /// No connection for this key remains open. Only sources that see the
    /// whole connection set (table/socket polls) emit it, and only once no
    /// endpoint maps to the key any more: the key excludes the local port,
    /// so one closed socket does not close a key with parallel sockets.
    /// Drops the flow from the live open set; counts nothing.
    Closed,
    /// Several `Sent`/`Received` observations of one key folded into one
    /// event; counts exactly as the observations it replaces.
    Burst(FlowBurst),
}

/// Summed byte events of one key, see [`FlowActivity::Burst`]. The event's
/// own timestamp is the last observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowBurst {
    pub sent_bytes: u64,
    pub recv_bytes: u64,
    pub sent_packets: u64,
    pub recv_packets: u64,
    /// Timestamp of the earliest folded observation.
    pub first_ts_unix_ms: UnixMs,
}

impl FlowActivity {
    /// Moved bytes or opened a connection (as opposed to merely being
    /// present). Idle time is measured from the last such event.
    pub const fn is_activity(self) -> bool {
        matches!(
            self,
            FlowActivity::Sent { .. }
                | FlowActivity::Received { .. }
                | FlowActivity::Connected
                | FlowActivity::Burst(_)
        )
    }

    /// Number of raw observations this activity stands for.
    pub const fn observations(self) -> u64 {
        match self {
            FlowActivity::Burst(burst) => burst.sent_packets + burst.recv_packets,
            _ => 1,
        }
    }

    /// Earliest observation time given the event timestamp.
    const fn first_ts(self, ts_unix_ms: UnixMs) -> UnixMs {
        match self {
            FlowActivity::Burst(burst) => burst.first_ts_unix_ms,
            _ => ts_unix_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowEvent {
    pub key: FlowKey,
    pub activity: FlowActivity,
    pub ts_unix_ms: UnixMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FlowCounters {
    pub bytes_sent: u64,
    pub bytes_recv: u64,
    pub packets_sent: u64,
    pub packets_recv: u64,
    pub connections: u64,
    pub first_seen_unix_ms: UnixMs,
    pub last_seen_unix_ms: UnixMs,
}

impl FlowCounters {
    fn start(ts_unix_ms: UnixMs) -> Self {
        Self {
            first_seen_unix_ms: ts_unix_ms,
            last_seen_unix_ms: ts_unix_ms,
            ..Self::default()
        }
    }

    fn apply(&mut self, activity: FlowActivity, ts_unix_ms: UnixMs) {
        match activity {
            FlowActivity::Sent { bytes } => {
                self.bytes_sent = self.bytes_sent.saturating_add(bytes);
                self.packets_sent = self.packets_sent.saturating_add(1);
            }
            FlowActivity::Received { bytes } => {
                self.bytes_recv = self.bytes_recv.saturating_add(bytes);
                self.packets_recv = self.packets_recv.saturating_add(1);
            }
            FlowActivity::Connected => self.connections = self.connections.saturating_add(1),
            FlowActivity::Burst(burst) => {
                self.bytes_sent = self.bytes_sent.saturating_add(burst.sent_bytes);
                self.bytes_recv = self.bytes_recv.saturating_add(burst.recv_bytes);
                self.packets_sent = self.packets_sent.saturating_add(burst.sent_packets);
                self.packets_recv = self.packets_recv.saturating_add(burst.recv_packets);
            }
            FlowActivity::Seen | FlowActivity::Closed => {}
        }
        self.first_seen_unix_ms = self.first_seen_unix_ms.min(activity.first_ts(ts_unix_ms));
        self.last_seen_unix_ms = self.last_seen_unix_ms.max(ts_unix_ms);
    }

    /// Any byte/connect event counted (a `Seen`-only span has none).
    pub fn had_activity(&self) -> bool {
        self.packets_sent > 0 || self.packets_recv > 0 || self.connections > 0
    }

    /// Adds `other` into `self` (e.g. summing flows per app).
    pub fn merge(&mut self, other: &FlowCounters) {
        self.bytes_sent = self.bytes_sent.saturating_add(other.bytes_sent);
        self.bytes_recv = self.bytes_recv.saturating_add(other.bytes_recv);
        self.packets_sent = self.packets_sent.saturating_add(other.packets_sent);
        self.packets_recv = self.packets_recv.saturating_add(other.packets_recv);
        self.connections = self.connections.saturating_add(other.connections);
        self.first_seen_unix_ms = self.first_seen_unix_ms.min(other.first_seen_unix_ms);
        self.last_seen_unix_ms = self.last_seen_unix_ms.max(other.last_seen_unix_ms);
    }

    /// Send rate over a window (bytes/s); `0.0` for an empty window.
    pub fn tx_bps(&self, window_ms: u64) -> f64 {
        rate(self.bytes_sent, window_ms)
    }

    /// Receive rate over a window (bytes/s); `0.0` for an empty window.
    pub fn rx_bps(&self, window_ms: u64) -> f64 {
        rate(self.bytes_recv, window_ms)
    }
}

fn rate(bytes: u64, window_ms: u64) -> f64 {
    if window_ms == 0 {
        0.0
    } else {
        bytes as f64 * 1_000.0 / window_ms as f64
    }
}

/// Lifetime state of a flow in the live open set (survives window drains).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OpenFlow {
    first_seen_unix_ms: UnixMs,
    /// Last event of any kind, including `Seen`.
    last_seen_unix_ms: UnixMs,
    /// Last byte/connect event; `None` while only ever `Seen`.
    last_active_unix_ms: Option<UnixMs>,
}

impl OpenFlow {
    fn start(ts_unix_ms: UnixMs) -> Self {
        Self {
            first_seen_unix_ms: ts_unix_ms,
            last_seen_unix_ms: ts_unix_ms,
            last_active_unix_ms: None,
        }
    }

    fn observe(&mut self, activity: FlowActivity, ts_unix_ms: UnixMs) {
        self.first_seen_unix_ms = self.first_seen_unix_ms.min(activity.first_ts(ts_unix_ms));
        self.last_seen_unix_ms = self.last_seen_unix_ms.max(ts_unix_ms);
        if activity.is_activity() {
            self.last_active_unix_ms = Some(
                self.last_active_unix_ms
                    .map_or(ts_unix_ms, |last| last.max(ts_unix_ms)),
            );
        }
    }

    /// When the flow went idle. With measurable activity (byte counts) that
    /// is its last byte/connect event, or when tracking began if it has only
    /// ever been seen; otherwise it is the last sighting of any kind.
    fn idle_from(&self, activity_measurable: bool) -> UnixMs {
        if activity_measurable {
            self.last_active_unix_ms.unwrap_or(self.first_seen_unix_ms)
        } else {
            self.last_seen_unix_ms
        }
    }
}

/// The live open-connection set, carried across a collector restart so the
/// first view after it is not blank (see [`FlowAggregator::take_open`]).
#[derive(Debug, Clone, Default)]
pub struct OpenFlows(HashMap<FlowKey, OpenFlow>);

impl OpenFlows {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One row of a live snapshot: a currently open flow and its traffic in the
/// window just ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveFlow {
    pub key: FlowKey,
    /// Bytes/packets/connections in this window only (zero when idle);
    /// `first_seen`/`last_seen` span the flow's whole open lifetime.
    pub counters: FlowCounters,
    /// Milliseconds since the flow last moved bytes or connected. `None`
    /// when it was active in this window or activity is not measurable.
    pub idle_ms: Option<u64>,
}

impl LiveFlow {
    /// [`Self::idle_ms`] in whole seconds (floored, saturating).
    pub fn idle_secs(&self) -> Option<u32> {
        self.idle_ms
            .map(|ms| u32::try_from(ms / 1_000).unwrap_or(u32::MAX))
    }
}

/// One completed rollup bucket row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowBucket {
    pub bucket_start_unix_ms: UnixMs,
    pub key: FlowKey,
    pub counters: FlowCounters,
}

/// Aggregates [`FlowEvent`]s into three views:
///
/// - **live window**: counters since the last [`Self::drain_live`] or
///   [`Self::live_snapshot`] (pushed to subscribers every ~1s);
/// - **open set**: every flow still considered open, kept across windows
///   until a `Closed` event or until it has been idle past the prune
///   threshold - so an idle but open connection stays in consecutive live
///   snapshots instead of only in windows where it happened to have events;
/// - **buckets**: counters per `bucket_ms` window keyed by event time,
///   drained once complete with [`Self::drain_completed`] (persisted every
///   ~60s).
///
/// Memory is bounded by `max_flows` per view: events for new keys beyond the
/// cap are dropped and counted in [`Self::dropped_events`] (surface it in
/// collector health alongside ETW `EventsLost`).
#[derive(Debug)]
pub struct FlowAggregator {
    bucket_ms: i64,
    max_flows: usize,
    live: HashMap<FlowKey, FlowCounters>,
    open: HashMap<FlowKey, OpenFlow>,
    buckets: BTreeMap<UnixMs, HashMap<FlowKey, FlowCounters>>,
    dropped_events: u64,
}

impl Default for FlowAggregator {
    fn default() -> Self {
        Self::new(Self::DEFAULT_BUCKET_MS, Self::DEFAULT_MAX_FLOWS)
    }
}

impl FlowAggregator {
    pub const DEFAULT_BUCKET_MS: i64 = 60_000;
    pub const DEFAULT_MAX_FLOWS: usize = 65_536;

    /// # Panics
    /// If `bucket_ms <= 0` or `max_flows == 0`.
    pub fn new(bucket_ms: i64, max_flows: usize) -> Self {
        assert!(bucket_ms > 0, "bucket_ms must be positive");
        assert!(max_flows > 0, "max_flows must be positive");
        Self {
            bucket_ms,
            max_flows,
            live: HashMap::new(),
            open: HashMap::new(),
            buckets: BTreeMap::new(),
            dropped_events: 0,
        }
    }

    pub fn bucket_ms(&self) -> i64 {
        self.bucket_ms
    }

    /// Start of the bucket containing `ts_unix_ms`.
    pub fn bucket_start(&self, ts_unix_ms: UnixMs) -> UnixMs {
        ts_unix_ms - ts_unix_ms.rem_euclid(self.bucket_ms)
    }

    /// Seeds the open set carried over from a previous run (see
    /// [`Self::take_open`]). Flows the new source never refreshes age out
    /// through the normal idle prune.
    pub fn with_open(mut self, open: OpenFlows) -> Self {
        // Same `max_flows` on both sides, so the carried set fits the cap.
        self.open = open.0;
        self
    }

    /// Moves the open set out, for [`Self::with_open`] on restart.
    pub fn take_open(&mut self) -> OpenFlows {
        OpenFlows(std::mem::take(&mut self.open))
    }

    pub fn record(&mut self, event: FlowEvent) {
        if event.activity == FlowActivity::Closed {
            // The window counters stay, so this window still reports what
            // the flow moved before it closed; the next one drops it.
            self.open.remove(&event.key);
            return;
        }
        let bucket_start = self.bucket_start(event.ts_unix_ms);
        let max_flows = self.max_flows;
        let live_full = (self.live.len() >= max_flows && !self.live.contains_key(&event.key))
            || (self.open.len() >= max_flows && !self.open.contains_key(&event.key));
        let bucket = self.buckets.entry(bucket_start).or_default();
        let bucket_full = bucket.len() >= max_flows && !bucket.contains_key(&event.key);
        if live_full || bucket_full {
            if bucket.is_empty() {
                self.buckets.remove(&bucket_start);
            }
            self.dropped_events += 1;
            return;
        }
        bucket
            .entry(event.key)
            .or_insert_with(|| FlowCounters::start(event.ts_unix_ms))
            .apply(event.activity, event.ts_unix_ms);
        self.live
            .entry(event.key)
            .or_insert_with(|| FlowCounters::start(event.ts_unix_ms))
            .apply(event.activity, event.ts_unix_ms);
        self.open
            .entry(event.key)
            .or_insert_with(|| OpenFlow::start(event.ts_unix_ms))
            .observe(event.activity, event.ts_unix_ms);
    }

    /// Counters accumulated since the previous call; resets the live window
    /// (the open set is untouched).
    pub fn drain_live(&mut self) -> Vec<(FlowKey, FlowCounters)> {
        self.live.drain().collect()
    }

    /// Every currently open flow with its traffic in the window just ended,
    /// then resets the window.
    ///
    /// First, open flows idle for longer than `idle_prune_ms` are pruned.
    /// `activity_measurable` says whether a flow's bytes are counted (per
    /// key: Linux socket polls count TCP bytes but not UDP). When they are,
    /// idle time runs from the last byte/connect event and is reported in
    /// [`LiveFlow::idle_ms`]; when they are not, it runs from the last
    /// sighting of any kind (a table poll re-sees every open endpoint) and
    /// `idle_ms` is `None` - unknown, never `0`.
    ///
    /// A flow closed during the window but active in it is still reported
    /// once, so its final bytes are not lost.
    pub fn live_snapshot(
        &mut self,
        now_unix_ms: UnixMs,
        idle_prune_ms: i64,
        activity_measurable: impl Fn(&FlowKey) -> bool,
    ) -> Vec<LiveFlow> {
        self.open.retain(|key, flow| {
            now_unix_ms.saturating_sub(flow.idle_from(activity_measurable(key))) <= idle_prune_ms
        });
        let mut window = std::mem::take(&mut self.live);
        let mut rows = Vec::with_capacity(self.open.len().max(window.len()));
        for (key, open) in &self.open {
            let mut counters = window.remove(key).unwrap_or_default();
            counters.first_seen_unix_ms = open.first_seen_unix_ms;
            counters.last_seen_unix_ms = open.last_seen_unix_ms;
            let idle_ms = (activity_measurable(key) && !counters.had_activity()).then(|| {
                u64::try_from(now_unix_ms.saturating_sub(open.idle_from(true))).unwrap_or(0)
            });
            rows.push(LiveFlow {
                key: *key,
                counters,
                idle_ms,
            });
        }
        // Closed during the window: report its traffic this once. A closed
        // flow that was merely seen has nothing to report and goes now.
        rows.extend(
            window
                .into_iter()
                .filter(|(_, counters)| counters.had_activity())
                .map(|(key, counters)| LiveFlow {
                    key,
                    counters,
                    idle_ms: None,
                }),
        );
        rows
    }

    /// Flows currently in the open set.
    pub fn open_count(&self) -> usize {
        self.open.len()
    }

    /// Removes and returns every bucket that ended at or before `now_unix_ms`.
    pub fn drain_completed(&mut self, now_unix_ms: UnixMs) -> Vec<FlowBucket> {
        let open_from = self.bucket_start(now_unix_ms);
        let open = self.buckets.split_off(&open_from);
        let completed = std::mem::replace(&mut self.buckets, open);
        Self::flatten(completed)
    }

    /// Removes and returns every bucket, complete or not (shutdown flush).
    pub fn drain_all(&mut self) -> Vec<FlowBucket> {
        Self::flatten(std::mem::take(&mut self.buckets))
    }

    /// Events dropped because a view reached `max_flows`.
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    fn flatten(buckets: BTreeMap<UnixMs, HashMap<FlowKey, FlowCounters>>) -> Vec<FlowBucket> {
        buckets
            .into_iter()
            .flat_map(|(bucket_start_unix_ms, flows)| {
                flows.into_iter().map(move |(key, counters)| FlowBucket {
                    bucket_start_unix_ms,
                    key,
                    counters,
                })
            })
            .collect()
    }
}

/// Tracks which app identity ids have been seen, to emit
/// `ActivityEvent::NewAppConnection` exactly once per id. Preload it from
/// persistence on start so restarts do not re-announce known apps. The
/// shared unknown-process identity ([`UNKNOWN_PROCESS_ID`]) is never
/// reported: it stands for many unrelated processes, not one new app.
#[derive(Debug, Clone)]
pub struct FirstSeenTracker<K: Hash + Eq> {
    seen: HashSet<K>,
}

impl<K: Hash + Eq> Default for FirstSeenTracker<K> {
    fn default() -> Self {
        Self {
            seen: HashSet::new(),
        }
    }
}

impl<K: Hash + Eq + Borrow<str>> FirstSeenTracker<K> {
    pub fn new(known: impl IntoIterator<Item = K>) -> Self {
        Self {
            seen: known.into_iter().collect(),
        }
    }

    /// `true` only the first time `key` is observed; always `false` for
    /// [`UNKNOWN_PROCESS_ID`].
    pub fn observe(&mut self, key: K) -> bool {
        if key.borrow() == UNKNOWN_PROCESS_ID {
            return false;
        }
        self.seen.insert(key)
    }

    /// `true` when [`Self::observe`] would report `key` as first seen.
    pub fn is_new(&self, key: &str) -> bool {
        key != UNKNOWN_PROCESS_ID && !self.seen.contains(key)
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn key(pid: u32, port: u16) -> FlowKey {
        FlowKey {
            process: ProcessKey {
                pid,
                start_time_ticks: 1,
            },
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            remote_ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
            remote_port: port,
        }
    }

    fn event(key: FlowKey, activity: FlowActivity, ts_unix_ms: UnixMs) -> FlowEvent {
        FlowEvent {
            key,
            activity,
            ts_unix_ms,
        }
    }

    #[test]
    fn live_view_sums_and_resets() {
        let mut agg = FlowAggregator::default();
        let k = key(1, 443);
        agg.record(event(k, FlowActivity::Connected, 1_000));
        agg.record(event(k, FlowActivity::Sent { bytes: 100 }, 1_100));
        agg.record(event(k, FlowActivity::Received { bytes: 400 }, 1_050));
        agg.record(event(k, FlowActivity::Sent { bytes: 50 }, 1_200));

        let live = agg.drain_live();
        assert_eq!(live.len(), 1);
        let (_, c) = live[0];
        assert_eq!((c.bytes_sent, c.bytes_recv), (150, 400));
        assert_eq!((c.packets_sent, c.packets_recv, c.connections), (2, 1, 1));
        assert_eq!((c.first_seen_unix_ms, c.last_seen_unix_ms), (1_000, 1_200));
        assert_eq!(c.tx_bps(1_000), 150.0);
        assert_eq!(c.rx_bps(0), 0.0);
        assert!(agg.drain_live().is_empty());
    }

    #[test]
    fn buckets_split_on_event_time_and_drain_when_complete() {
        let mut agg = FlowAggregator::new(60_000, 16);
        let k = key(1, 443);
        agg.record(event(k, FlowActivity::Sent { bytes: 1 }, 59_999));
        agg.record(event(k, FlowActivity::Sent { bytes: 2 }, 60_000));
        agg.record(event(key(2, 53), FlowActivity::Seen, 61_000));

        assert!(agg.drain_completed(59_999).is_empty());
        let first = agg.drain_completed(60_000);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].bucket_start_unix_ms, 0);
        assert_eq!(first[0].counters.bytes_sent, 1);

        assert!(agg.drain_completed(119_999).is_empty());
        let mut second = agg.drain_completed(120_000);
        second.sort_by_key(|b| b.key.process.pid);
        assert_eq!(second.len(), 2);
        assert!(second.iter().all(|b| b.bucket_start_unix_ms == 60_000));
        assert_eq!(second[0].counters.bytes_sent, 2);
        assert_eq!(second[1].counters.bytes_sent, 0);
        assert!(agg.drain_all().is_empty());
    }

    #[test]
    fn negative_timestamps_floor_to_bucket_start() {
        let agg = FlowAggregator::new(60_000, 1);
        assert_eq!(agg.bucket_start(-1), -60_000);
        assert_eq!(agg.bucket_start(120_001), 120_000);
    }

    #[test]
    fn degraded_seen_events_count_no_bytes() {
        let mut agg = FlowAggregator::default();
        agg.record(event(key(1, 443), FlowActivity::Seen, 5));
        let flushed = agg.drain_all();
        assert_eq!(flushed.len(), 1);
        assert_eq!(
            flushed[0].counters,
            FlowCounters {
                first_seen_unix_ms: 5,
                last_seen_unix_ms: 5,
                ..FlowCounters::default()
            }
        );
    }

    #[test]
    fn cardinality_cap_drops_new_keys_only() {
        let mut agg = FlowAggregator::new(60_000, 2);
        agg.record(event(key(1, 1), FlowActivity::Sent { bytes: 1 }, 0));
        agg.record(event(key(1, 2), FlowActivity::Sent { bytes: 1 }, 0));
        agg.record(event(key(1, 3), FlowActivity::Sent { bytes: 1 }, 0));
        agg.record(event(key(1, 1), FlowActivity::Sent { bytes: 1 }, 0));
        assert_eq!(agg.dropped_events(), 1);
        let live = agg.drain_live();
        assert_eq!(live.len(), 2);
        assert_eq!(live.iter().map(|(_, c)| c.bytes_sent).sum::<u64>(), 3);
    }

    #[test]
    fn counters_merge() {
        let mut total = FlowCounters::start(10);
        total.apply(FlowActivity::Sent { bytes: 5 }, 10);
        let mut other = FlowCounters::start(3);
        other.apply(FlowActivity::Received { bytes: 7 }, 20);
        total.merge(&other);
        assert_eq!((total.bytes_sent, total.bytes_recv), (5, 7));
        assert_eq!((total.first_seen_unix_ms, total.last_seen_unix_ms), (3, 20));
    }

    const PRUNE_MS: i64 = 15_000;

    fn measurable(_: &FlowKey) -> bool {
        true
    }

    fn unmeasurable(_: &FlowKey) -> bool {
        false
    }

    /// An open connection with no traffic stays in every snapshot (not only
    /// the ones where it happened to have events) and reports how long it
    /// has been idle.
    #[test]
    fn open_idle_flow_stays_in_consecutive_snapshots_with_its_idle_time() {
        let mut agg = FlowAggregator::default();
        let k = key(1, 443);
        agg.record(event(k, FlowActivity::Connected, 1_000));
        agg.record(event(k, FlowActivity::Sent { bytes: 10 }, 1_500));

        let first = agg.live_snapshot(2_000, PRUNE_MS, measurable);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].counters.bytes_sent, 10);
        assert_eq!(first[0].idle_ms, None, "active this window");

        for (now, idle_secs) in [(3_000, 1), (4_000, 2), (8_600, 7)] {
            let snapshot = agg.live_snapshot(now, PRUNE_MS, measurable);
            assert_eq!(snapshot.len(), 1, "idle flow listed at {now}");
            let row = snapshot[0];
            assert_eq!(row.key, k);
            assert_eq!((row.counters.bytes_sent, row.counters.bytes_recv), (0, 0));
            assert_eq!(row.idle_secs(), Some(idle_secs));
            assert_eq!(row.counters.first_seen_unix_ms, 1_000);
        }

        agg.record(event(k, FlowActivity::Received { bytes: 5 }, 9_000));
        let active = agg.live_snapshot(9_500, PRUNE_MS, measurable);
        assert_eq!(active[0].idle_ms, None, "activity resets idle");
        assert_eq!(active[0].counters.bytes_recv, 5);
    }

    #[test]
    fn flow_idle_past_the_threshold_is_pruned_and_the_threshold_is_honoured() {
        let mut agg = FlowAggregator::default();
        agg.record(event(key(1, 443), FlowActivity::Sent { bytes: 1 }, 0));
        agg.record(event(key(2, 443), FlowActivity::Sent { bytes: 1 }, 0));

        assert_eq!(agg.live_snapshot(15_000, 15_000, measurable).len(), 2);
        assert!(agg.live_snapshot(15_001, 15_000, measurable).is_empty());

        // A shorter threshold takes effect on the very next snapshot.
        let mut agg = FlowAggregator::default();
        agg.record(event(key(1, 443), FlowActivity::Sent { bytes: 1 }, 0));
        assert_eq!(agg.live_snapshot(6_000, 15_000, measurable).len(), 1);
        assert!(agg.live_snapshot(6_000, 5_000, measurable).is_empty());
    }

    /// Without byte counts (table polls) idle time is unknown: re-sightings
    /// keep the flow listed and `idle_ms` stays `None`, never `0`.
    #[test]
    fn unmeasurable_flows_are_kept_alive_by_sightings_and_report_no_idle_time() {
        let mut agg = FlowAggregator::default();
        let k = key(1, 443);
        agg.record(event(k, FlowActivity::Connected, 0));
        for poll in 1..=20 {
            agg.record(event(k, FlowActivity::Seen, poll * 2_000));
            let snapshot = agg.live_snapshot(poll * 2_000 + 1_000, PRUNE_MS, unmeasurable);
            assert_eq!(snapshot.len(), 1, "open endpoint listed at poll {poll}");
            assert_eq!(snapshot[0].idle_ms, None);
        }
        // No longer seen: pruned once the threshold passes.
        assert!(agg
            .live_snapshot(40_000 + 15_001, PRUNE_MS, unmeasurable)
            .is_empty());
    }

    #[test]
    fn closed_flow_disappears() {
        let mut agg = FlowAggregator::default();
        let idle = key(1, 443);
        let busy = key(2, 443);
        agg.record(event(idle, FlowActivity::Connected, 0));
        agg.record(event(busy, FlowActivity::Connected, 0));
        assert_eq!(agg.live_snapshot(1_000, PRUNE_MS, measurable).len(), 2);

        agg.record(event(idle, FlowActivity::Closed, 1_500));
        agg.record(event(busy, FlowActivity::Sent { bytes: 9 }, 1_600));
        agg.record(event(busy, FlowActivity::Closed, 1_700));
        let closing = agg.live_snapshot(2_000, PRUNE_MS, measurable);
        assert_eq!(closing.len(), 1, "idle closed flow is gone at once");
        assert_eq!(closing[0].key, busy, "final bytes still reported once");
        assert_eq!(closing[0].counters.bytes_sent, 9);
        assert!(agg.live_snapshot(3_000, PRUNE_MS, measurable).is_empty());
        assert_eq!(agg.open_count(), 0);
    }

    #[test]
    fn open_set_survives_a_restart_hand_over() {
        let mut agg = FlowAggregator::default();
        agg.record(event(key(1, 443), FlowActivity::Sent { bytes: 1 }, 0));
        let carried = agg.take_open();
        assert_eq!(carried.len(), 1);
        let mut restarted = FlowAggregator::default().with_open(carried);
        let snapshot = restarted.live_snapshot(1_000, PRUNE_MS, measurable);
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].idle_secs(), Some(1));
    }

    #[test]
    fn first_seen_tracker_reports_once() {
        let mut tracker = FirstSeenTracker::new(["known".to_string()]);
        assert!(!tracker.observe("known".to_string()));
        assert!(tracker.observe("new".to_string()));
        assert!(!tracker.observe("new".to_string()));
        assert_eq!(tracker.len(), 2);
    }

    #[test]
    fn first_seen_tracker_never_reports_the_unknown_process() {
        let mut tracker = FirstSeenTracker::<String>::new([]);
        assert!(!tracker.observe(UNKNOWN_PROCESS_ID.to_string()));
        assert!(!tracker.observe(UNKNOWN_PROCESS_ID.to_string()));
        assert!(tracker.is_empty());
    }
}
