//! Folds repeated byte events of one flow key into one [`FlowActivity::Burst`]
//! before they cross to the aggregator, so a busy connection costs one event
//! per flush instead of one per packet.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::flow::{FlowActivity, FlowBurst, FlowEvent, FlowKey};

#[derive(Debug, Clone, Copy)]
struct Pending {
    burst: FlowBurst,
    last_ts_unix_ms: i64,
}

/// Per-key accumulator for `Sent`/`Received` events. Every other activity
/// flushes its key first and then passes through unmerged, so the per-key
/// order the aggregator sees is unchanged.
#[derive(Debug)]
pub struct FlowCoalescer {
    max_age: Duration,
    max_events: usize,
    pending: HashMap<FlowKey, Pending>,
    pending_events: usize,
    window_start: Option<Instant>,
}

impl FlowCoalescer {
    pub const DEFAULT_MAX_AGE: Duration = Duration::from_millis(100);
    pub const DEFAULT_MAX_EVENTS: usize = 512;

    pub fn new(max_age: Duration, max_events: usize) -> Self {
        Self {
            max_age,
            max_events: max_events.max(1),
            pending: HashMap::new(),
            pending_events: 0,
            window_start: None,
        }
    }

    /// `true` while nothing is waiting to be flushed.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Takes one event. Everything that must reach the aggregator is passed
    /// to `emit`, in order.
    pub fn push(&mut self, event: FlowEvent, now: Instant, mut emit: impl FnMut(FlowEvent)) {
        let (sent, bytes) = match event.activity {
            FlowActivity::Sent { bytes } => (true, bytes),
            FlowActivity::Received { bytes } => (false, bytes),
            _ => {
                if let Some(pending) = self.pending.remove(&event.key) {
                    emit(Self::to_event(event.key, pending));
                }
                emit(event);
                return;
            }
        };
        let window_start = *self.window_start.get_or_insert(now);
        let entry = self.pending.entry(event.key).or_insert(Pending {
            burst: FlowBurst {
                sent_bytes: 0,
                recv_bytes: 0,
                sent_packets: 0,
                recv_packets: 0,
                first_ts_unix_ms: event.ts_unix_ms,
            },
            last_ts_unix_ms: event.ts_unix_ms,
        });
        if sent {
            entry.burst.sent_bytes = entry.burst.sent_bytes.saturating_add(bytes);
            entry.burst.sent_packets += 1;
        } else {
            entry.burst.recv_bytes = entry.burst.recv_bytes.saturating_add(bytes);
            entry.burst.recv_packets += 1;
        }
        entry.burst.first_ts_unix_ms = entry.burst.first_ts_unix_ms.min(event.ts_unix_ms);
        entry.last_ts_unix_ms = entry.last_ts_unix_ms.max(event.ts_unix_ms);
        self.pending_events += 1;
        if self.pending_events >= self.max_events
            || now.saturating_duration_since(window_start) >= self.max_age
        {
            self.flush(emit);
        }
    }

    /// Emits everything pending when the oldest pending event is at least
    /// `max_age` old (the timer path for a source that went quiet).
    pub fn flush_due(&mut self, now: Instant, emit: impl FnMut(FlowEvent)) {
        if let Some(start) = self.window_start {
            if now.saturating_duration_since(start) >= self.max_age {
                self.flush(emit);
            }
        }
    }

    /// Emits everything pending.
    pub fn flush(&mut self, mut emit: impl FnMut(FlowEvent)) {
        for (key, pending) in self.pending.drain() {
            emit(Self::to_event(key, pending));
        }
        self.pending_events = 0;
        self.window_start = None;
    }

    fn to_event(key: FlowKey, pending: Pending) -> FlowEvent {
        FlowEvent {
            key,
            activity: FlowActivity::Burst(pending.burst),
            ts_unix_ms: pending.last_ts_unix_ms,
        }
    }
}

impl Default for FlowCoalescer {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MAX_AGE, Self::DEFAULT_MAX_EVENTS)
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use uplink_core::identity::ProcessKey;
    use uplink_proto::network::{Direction, Transport};

    use super::super::flow::FlowAggregator;
    use super::*;

    fn key(pid: u32) -> FlowKey {
        FlowKey {
            process: ProcessKey {
                pid,
                start_time_ticks: 1,
            },
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            remote_ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
            remote_port: 443,
        }
    }

    fn ev(key: FlowKey, activity: FlowActivity, ts: i64) -> FlowEvent {
        FlowEvent {
            key,
            activity,
            ts_unix_ms: ts,
        }
    }

    fn collect(coalescer: &mut FlowCoalescer, events: &[(FlowEvent, Instant)]) -> Vec<FlowEvent> {
        let mut out = Vec::new();
        for (event, now) in events {
            coalescer.push(*event, *now, |e| out.push(e));
        }
        out
    }

    #[test]
    fn repeated_key_becomes_one_event_with_summed_bytes() {
        let mut c = FlowCoalescer::new(Duration::from_secs(60), 1_000);
        let t = Instant::now();
        let k = key(1);
        let input: Vec<_> = (0..100)
            .map(|i| (ev(k, FlowActivity::Sent { bytes: 10 }, 1_000 + i), t))
            .collect();
        assert!(collect(&mut c, &input).is_empty());
        let mut out = Vec::new();
        c.flush(|e| out.push(e));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].ts_unix_ms, 1_099);
        assert_eq!(
            out[0].activity,
            FlowActivity::Burst(FlowBurst {
                sent_bytes: 1_000,
                recv_bytes: 0,
                sent_packets: 100,
                recv_packets: 0,
                first_ts_unix_ms: 1_000,
            })
        );
        assert_eq!(out[0].activity.observations(), 100);
        assert!(c.is_empty());
    }

    #[test]
    fn open_and_close_flush_pending_first_and_pass_through() {
        let mut c = FlowCoalescer::new(Duration::from_secs(60), 1_000);
        let t = Instant::now();
        let k = key(1);
        let other = key(2);
        let out = collect(
            &mut c,
            &[
                (ev(other, FlowActivity::Sent { bytes: 5 }, 1_000), t),
                (ev(k, FlowActivity::Connected, 1_001), t),
                (ev(k, FlowActivity::Sent { bytes: 7 }, 1_002), t),
                (ev(k, FlowActivity::Received { bytes: 9 }, 1_003), t),
                (ev(k, FlowActivity::Closed, 1_004), t),
            ],
        );
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].activity, FlowActivity::Connected);
        assert!(matches!(out[1].activity, FlowActivity::Burst(b)
            if b.sent_bytes == 7 && b.recv_bytes == 9));
        assert_eq!(out[2].activity, FlowActivity::Closed);
        // The unrelated key is still pending and is not reordered.
        assert!(!c.is_empty());
    }

    #[test]
    fn flushes_on_count() {
        let mut c = FlowCoalescer::new(Duration::from_secs(60), 3);
        let t = Instant::now();
        let k = key(1);
        let input: Vec<_> = (0..3)
            .map(|i| (ev(k, FlowActivity::Sent { bytes: 1 }, i), t))
            .collect();
        let out = collect(&mut c, &input);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].activity.observations(), 3);
        assert!(c.is_empty());
    }

    #[test]
    fn flushes_on_age() {
        let mut c = FlowCoalescer::new(Duration::from_millis(100), 1_000);
        let t = Instant::now();
        let k = key(1);
        let out = collect(
            &mut c,
            &[
                (ev(k, FlowActivity::Sent { bytes: 1 }, 1), t),
                (
                    ev(k, FlowActivity::Sent { bytes: 1 }, 2),
                    t + Duration::from_millis(99),
                ),
            ],
        );
        assert!(out.is_empty());
        let out = collect(
            &mut c,
            &[(
                ev(k, FlowActivity::Sent { bytes: 1 }, 3),
                t + Duration::from_millis(100),
            )],
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].activity.observations(), 3);
    }

    #[test]
    fn flush_due_emits_only_after_max_age() {
        let mut c = FlowCoalescer::new(Duration::from_millis(100), 1_000);
        let t = Instant::now();
        collect(
            &mut c,
            &[(ev(key(1), FlowActivity::Received { bytes: 4 }, 1), t)],
        );
        let mut out = Vec::new();
        c.flush_due(t + Duration::from_millis(50), |e| out.push(e));
        assert!(out.is_empty());
        c.flush_due(t + Duration::from_millis(100), |e| out.push(e));
        assert_eq!(out.len(), 1);
        assert!(c.is_empty());
    }

    #[test]
    fn aggregator_totals_match_uncoalesced() {
        let (a, b) = (key(1), key(2));
        let mut input = Vec::new();
        for i in 0..200_i64 {
            let k = if i % 3 == 0 { b } else { a };
            let activity = match i % 4 {
                0 => FlowActivity::Sent {
                    bytes: 100 + i as u64,
                },
                _ => FlowActivity::Received {
                    bytes: 7 * i as u64,
                },
            };
            input.push(ev(k, activity, 59_900 + i));
            if i == 50 {
                input.push(ev(a, FlowActivity::Connected, 59_950));
            }
            if i == 150 {
                input.push(ev(a, FlowActivity::Closed, 60_050));
            }
        }

        let mut plain = FlowAggregator::default();
        for event in &input {
            plain.record(*event);
        }

        let mut coalesced = FlowAggregator::default();
        let mut c = FlowCoalescer::new(Duration::from_secs(60), 16);
        let t = Instant::now();
        for event in &input {
            c.push(*event, t, |e| coalesced.record(e));
        }
        c.flush(|e| coalesced.record(e));

        let sorted = |mut rows: Vec<(FlowKey, crate::network::common::FlowCounters)>| {
            rows.sort_by_key(|(k, _)| k.process.pid);
            rows
        };
        assert_eq!(sorted(plain.drain_live()), sorted(coalesced.drain_live()));
        assert_eq!(plain.open_count(), coalesced.open_count());
        assert_eq!(plain.dropped_events(), coalesced.dropped_events());
    }
}
