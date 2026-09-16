//! Flow aggregation: raw per-event observations from ETW/eBPF (or periodic
//! connection-table polls) folded into per-flow counters.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::net::IpAddr;

use uplink_core::identity::ProcessKey;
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
            FlowActivity::Seen => {}
        }
        self.first_seen_unix_ms = self.first_seen_unix_ms.min(ts_unix_ms);
        self.last_seen_unix_ms = self.last_seen_unix_ms.max(ts_unix_ms);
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

/// One completed rollup bucket row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowBucket {
    pub bucket_start_unix_ms: UnixMs,
    pub key: FlowKey,
    pub counters: FlowCounters,
}

/// Aggregates [`FlowEvent`]s into two views:
///
/// - **live**: counters since the last [`Self::drain_live`] (pushed to
///   subscribers every ~1s);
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

    pub fn record(&mut self, event: FlowEvent) {
        let bucket_start = self.bucket_start(event.ts_unix_ms);
        let max_flows = self.max_flows;
        let live_full = self.live.len() >= max_flows && !self.live.contains_key(&event.key);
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
    }

    /// Counters accumulated since the previous call; resets the live view.
    pub fn drain_live(&mut self) -> Vec<(FlowKey, FlowCounters)> {
        self.live.drain().collect()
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

/// Tracks which keys (usually `AppIdentity::id`) have been seen, to emit
/// `ActivityEvent::NewAppConnection` exactly once per key. Preload it from
/// persistence on start so restarts do not re-announce known apps.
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

impl<K: Hash + Eq> FirstSeenTracker<K> {
    pub fn new(known: impl IntoIterator<Item = K>) -> Self {
        Self {
            seen: known.into_iter().collect(),
        }
    }

    /// `true` only the first time `key` is observed.
    pub fn observe(&mut self, key: K) -> bool {
        self.seen.insert(key)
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

    #[test]
    fn first_seen_tracker_reports_once() {
        let mut tracker = FirstSeenTracker::new(["known".to_string()]);
        assert!(!tracker.observe("known".to_string()));
        assert!(tracker.observe("new".to_string()));
        assert!(!tracker.observe("new".to_string()));
        assert_eq!(tracker.len(), 2);
    }
}
