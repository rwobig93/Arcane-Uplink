//! Probe scheduling (item 2-6).
//!
//! - [`ProbeScheduler`] - per-target ping/trace cadence. First runs are spread
//!   over a jittered start window and every reschedule is jittered by
//!   +/- [`SchedulerConfig::jitter_fraction`], so many targets never probe in
//!   lock-step; [`ProbeScheduler::take_due`] enforces the concurrency cap.
//! - [`TtlSweep`] - the windowed TTL sweep shared by the degraded (ICMP-only)
//!   probers: TTL windows are probed concurrently, stopping at the
//!   destination or after a run of silent TTLs past the last answering hop.

use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::ops::RangeInclusive;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::task::JoinSet;
use uplink_proto::reachability::Target;

use super::prober::{HopSeries, ProbeError};

/// Deterministic xorshift64* generator. Jitter needs spread, not
/// cryptographic randomness.
#[derive(Debug, Clone)]
pub struct Jitter {
    state: u64,
}

impl Jitter {
    pub fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    /// Seeded from the wall clock.
    pub fn from_clock() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u64);
        Self::new(nanos ^ 0x9E37_79B9_7F4A_7C15)
    }

    /// Uniform in `[0, 1)`.
    pub fn next_unit(&mut self) -> f64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// `interval` scaled uniformly within `1 +/- fraction`.
    pub fn around(&mut self, interval: Duration, fraction: f64) -> Duration {
        let fraction = fraction.clamp(0.0, 1.0);
        interval.mul_f64(1.0 - fraction + 2.0 * fraction * self.next_unit())
    }

    /// Uniform in `[0, window)`.
    pub fn within(&mut self, window: Duration) -> Duration {
        window.mul_f64(self.next_unit())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SchedulerConfig {
    /// Reschedule jitter as a fraction of the interval.
    pub jitter_fraction: f64,
    /// New targets start at a random offset within this window (capped at the
    /// ping interval).
    pub start_window: Duration,
    /// Maximum runs in flight at once.
    pub max_concurrent: usize,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            jitter_fraction: 0.1,
            start_window: Duration::from_secs(15),
            max_concurrent: 4,
        }
    }
}

/// A run the caller should start now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueRun {
    pub target_id: String,
    /// Run a path trace after the ping series.
    pub with_trace: bool,
}

#[derive(Debug, Clone)]
struct Entry {
    ping_interval: Duration,
    trace_interval: Duration,
    next_ping: Instant,
    next_trace: Instant,
    in_flight: bool,
    run_now: bool,
}

/// Per-target ping/trace schedule with jitter and a concurrency cap. Pure
/// bookkeeping: the caller supplies `now` and runs what [`Self::take_due`]
/// returns, then reports back through [`Self::complete`].
#[derive(Debug, Clone)]
pub struct ProbeScheduler {
    config: SchedulerConfig,
    jitter: Jitter,
    entries: HashMap<String, Entry>,
}

impl ProbeScheduler {
    pub fn new(config: SchedulerConfig, jitter: Jitter) -> Self {
        Self {
            config,
            jitter,
            entries: HashMap::new(),
        }
    }

    pub fn config(&self) -> SchedulerConfig {
        self.config
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn in_flight(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| entry.in_flight)
            .count()
    }

    /// Adds or updates a target; disabled targets are removed. A new target's
    /// first run (which always traces, to seed the baseline) starts at a
    /// jittered offset.
    pub fn upsert(&mut self, target: &Target, now: Instant) {
        if !target.enabled {
            self.entries.remove(&target.id);
            return;
        }
        let ping_interval = Duration::from_secs(u64::from(target.ping_interval_secs.max(1)));
        let trace_interval = Duration::from_secs(u64::from(target.trace_interval_secs.max(1)));
        if let Some(entry) = self.entries.get_mut(&target.id) {
            entry.ping_interval = ping_interval;
            entry.trace_interval = trace_interval;
            entry.next_ping = entry.next_ping.min(now + ping_interval);
            entry.next_trace = entry.next_trace.min(now + trace_interval);
            return;
        }
        let first = now
            + self
                .jitter
                .within(self.config.start_window.min(ping_interval));
        self.entries.insert(
            target.id.clone(),
            Entry {
                ping_interval,
                trace_interval,
                next_ping: first,
                next_trace: first,
                in_flight: false,
                run_now: false,
            },
        );
    }

    pub fn remove(&mut self, target_id: &str) -> bool {
        self.entries.remove(target_id).is_some()
    }

    /// Marks a target to run (with a trace) at the next [`Self::take_due`].
    pub fn request_now(&mut self, target_id: &str) -> bool {
        self.entries
            .get_mut(target_id)
            .map(|entry| entry.run_now = true)
            .is_some()
    }

    /// Due runs, earliest first, limited by the free concurrency slots. The
    /// returned targets are in flight until [`Self::complete`].
    pub fn take_due(&mut self, now: Instant) -> Vec<DueRun> {
        let slots = self
            .config
            .max_concurrent
            .max(1)
            .saturating_sub(self.in_flight());
        let mut due: Vec<(Instant, String)> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.in_flight && (entry.run_now || entry.next_ping <= now))
            .map(|(id, entry)| {
                let at = if entry.run_now {
                    entry.next_ping.min(now)
                } else {
                    entry.next_ping
                };
                (at, id.clone())
            })
            .collect();
        due.sort();
        due.truncate(slots);
        due.into_iter()
            .filter_map(|(_, target_id)| {
                let entry = self.entries.get_mut(&target_id)?;
                let with_trace = entry.run_now || entry.next_trace <= now;
                entry.in_flight = true;
                entry.run_now = false;
                Some(DueRun {
                    target_id,
                    with_trace,
                })
            })
            .collect()
    }

    /// Reschedules a finished run.
    pub fn complete(&mut self, target_id: &str, now: Instant, traced: bool) {
        let fraction = self.config.jitter_fraction;
        let Some(entry) = self.entries.get_mut(target_id) else {
            return;
        };
        entry.in_flight = false;
        entry.next_ping = now + self.jitter.around(entry.ping_interval, fraction);
        if traced {
            entry.next_trace = now + self.jitter.around(entry.trace_interval, fraction);
        }
    }

    /// When the next run becomes due (`now` for pending run-now requests).
    pub fn next_wakeup(&self, now: Instant) -> Option<Instant> {
        self.entries
            .values()
            .filter(|entry| !entry.in_flight)
            .map(|entry| if entry.run_now { now } else { entry.next_ping })
            .min()
    }
}

/// Result of one TTL-limited ICMP echo sent by a degraded prober.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EchoOutcome {
    /// Echo reply from the destination.
    Reply {
        from: IpAddr,
        rtt_ms: f64,
    },
    /// ICMP time-exceeded from a transit hop.
    TimeExceeded {
        from: IpAddr,
        rtt_ms: f64,
    },
    /// ICMP destination-unreachable from `from`.
    Unreachable {
        from: IpAddr,
        rtt_ms: f64,
    },
    Lost,
}

/// Windowed TTL sweep for probers that send one TTL-limited echo at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TtlSweep {
    pub max_hops: u8,
    /// TTLs probed concurrently.
    pub window: u8,
    /// Stop after this many silent TTLs past the last answering hop. Never
    /// applied before any hop answered, so a destination behind silent hops
    /// (firewalled time-exceeded) is still found.
    pub silent_cutoff: u8,
}

impl TtlSweep {
    pub const DEFAULT_WINDOW: u8 = 8;
    pub const DEFAULT_SILENT_CUTOFF: u8 = 8;

    pub fn new(max_hops: u8) -> Self {
        Self {
            max_hops: max_hops.max(1),
            window: Self::DEFAULT_WINDOW,
            silent_cutoff: Self::DEFAULT_SILENT_CUTOFF,
        }
    }

    /// Next TTL window to probe given the (TTL-contiguous) hops so far.
    pub fn next_window(&self, done: &[HopSeries]) -> Option<RangeInclusive<u8>> {
        if done.iter().any(|hop| hop.is_destination) {
            return None;
        }
        let probed = done.iter().map(|hop| hop.ttl).max().unwrap_or(0);
        if probed >= self.max_hops {
            return None;
        }
        let last_answer = done
            .iter()
            .filter(|hop| hop.address.is_some())
            .map(|hop| hop.ttl)
            .max();
        if last_answer.is_some_and(|last| probed - last >= self.silent_cutoff) {
            return None;
        }
        let start = probed + 1;
        let end = start
            .saturating_add(self.window.max(1) - 1)
            .min(self.max_hops);
        Some(start..=end)
    }

    /// Folds one TTL's echo outcomes (in send order) into a [`HopSeries`].
    pub fn hop_series(ttl: u8, destination: IpAddr, outcomes: &[EchoOutcome]) -> HopSeries {
        let mut address = None;
        let mut is_destination = false;
        let rtts_ms = outcomes
            .iter()
            .map(|outcome| match *outcome {
                EchoOutcome::Reply { from, rtt_ms }
                | EchoOutcome::TimeExceeded { from, rtt_ms }
                | EchoOutcome::Unreachable { from, rtt_ms } => {
                    address = Some(from);
                    is_destination |= from == destination;
                    Some(rtt_ms)
                }
                EchoOutcome::Lost => None,
            })
            .collect();
        HopSeries {
            ttl,
            address,
            rtts_ms,
            is_destination,
        }
    }

    /// Sorts by TTL and drops anything past the destination.
    pub fn finish(mut hops: Vec<HopSeries>) -> Vec<HopSeries> {
        hops.sort_by_key(|hop| hop.ttl);
        if let Some(position) = hops.iter().position(|hop| hop.is_destination) {
            hops.truncate(position + 1);
        }
        hops
    }

    /// Drives `probe(ttl)` over the sweep.
    pub async fn run<F, Fut>(&self, probe: F) -> Result<Vec<HopSeries>, ProbeError>
    where
        F: Fn(u8) -> Fut,
        Fut: Future<Output = Result<HopSeries, ProbeError>> + Send + 'static,
    {
        let mut hops: Vec<HopSeries> = Vec::new();
        while let Some(window) = self.next_window(&hops) {
            let mut probes = JoinSet::new();
            for ttl in window {
                probes.spawn(probe(ttl));
            }
            while let Some(joined) = probes.join_next().await {
                let hop = joined.map_err(|err| ProbeError::Io(err.to_string()))??;
                hops.push(hop);
            }
            hops.sort_by_key(|hop| hop.ttl);
        }
        Ok(Self::finish(hops))
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;

    fn target(id: &str) -> Target {
        let mut target = Target::new(id, "192.0.2.1");
        target.ping_interval_secs = 60;
        target.trace_interval_secs = 300;
        target
    }

    fn scheduler(max_concurrent: usize) -> ProbeScheduler {
        ProbeScheduler::new(
            SchedulerConfig {
                max_concurrent,
                ..SchedulerConfig::default()
            },
            Jitter::new(42),
        )
    }

    #[test]
    fn jitter_stays_within_bounds_and_spreads() {
        let mut jitter = Jitter::new(7);
        let interval = Duration::from_secs(60);
        let samples: Vec<Duration> = (0..200).map(|_| jitter.around(interval, 0.1)).collect();
        assert!(samples
            .iter()
            .all(|d| *d >= Duration::from_secs(54) && *d <= Duration::from_secs(66)));
        let distinct: std::collections::HashSet<_> = samples.iter().collect();
        assert!(distinct.len() > 150);
        assert_eq!(jitter.around(interval, 0.0), interval);
    }

    #[test]
    fn first_runs_are_spread_and_trace() {
        let now = Instant::now();
        let mut scheduler = scheduler(100);
        for index in 0..20 {
            scheduler.upsert(&target(&format!("t{index}")), now);
        }
        let early = scheduler.take_due(now);
        assert!(early.len() < 20, "start offsets are jittered");
        let due = scheduler.take_due(now + Duration::from_secs(16));
        assert_eq!(
            early.len() + due.len(),
            20,
            "every start lies within the window"
        );
        assert!(early.iter().chain(&due).all(|run| run.with_trace));
    }

    #[test]
    fn concurrency_cap_limits_in_flight_runs() {
        let now = Instant::now();
        let mut scheduler = scheduler(2);
        for index in 0..5 {
            scheduler.upsert(&target(&format!("t{index}")), now);
        }
        let later = now + Duration::from_secs(20);
        let first = scheduler.take_due(later);
        assert_eq!(first.len(), 2);
        assert_eq!(scheduler.in_flight(), 2);
        assert!(scheduler.take_due(later).is_empty(), "cap reached");
        scheduler.complete(&first[0].target_id, later, true);
        assert_eq!(scheduler.take_due(later).len(), 1);
    }

    #[test]
    fn ping_only_until_the_trace_interval_elapses() {
        let now = Instant::now();
        let mut scheduler = scheduler(1);
        scheduler.upsert(&target("a"), now);
        let t0 = now + Duration::from_secs(20);
        assert!(scheduler.take_due(t0)[0].with_trace);
        scheduler.complete("a", t0, true);
        assert!(scheduler.take_due(t0).is_empty());
        let t1 = t0 + Duration::from_secs(67);
        assert_eq!(
            scheduler.take_due(t1),
            vec![DueRun {
                target_id: "a".into(),
                with_trace: false
            }]
        );
        scheduler.complete("a", t1, false);
        let t2 = t0 + Duration::from_secs(331);
        assert!(scheduler.take_due(t2)[0].with_trace);
    }

    #[test]
    fn echo_outcomes_fold_into_hop_series() {
        let dest = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9));
        let hop = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let transit = TtlSweep::hop_series(
            1,
            dest,
            &[
                EchoOutcome::Lost,
                EchoOutcome::TimeExceeded {
                    from: hop,
                    rtt_ms: 2.0,
                },
            ],
        );
        assert_eq!(transit.address, Some(hop));
        assert_eq!(transit.rtts_ms, vec![None, Some(2.0)]);
        assert!(!transit.is_destination);
        let reached = TtlSweep::hop_series(
            4,
            dest,
            &[EchoOutcome::Reply {
                from: dest,
                rtt_ms: 9.0,
            }],
        );
        assert!(reached.is_destination);
        assert_eq!(
            TtlSweep::hop_series(5, dest, &[EchoOutcome::Lost]).address,
            None
        );
    }

    #[test]
    fn run_now_and_disable() {
        let now = Instant::now();
        let mut scheduler = scheduler(4);
        scheduler.upsert(&target("a"), now);
        assert!(scheduler.request_now("a"));
        assert!(!scheduler.request_now("missing"));
        assert_eq!(scheduler.next_wakeup(now), Some(now));
        let due = scheduler.take_due(now);
        assert_eq!(
            due,
            vec![DueRun {
                target_id: "a".into(),
                with_trace: true
            }]
        );
        let mut disabled = target("a");
        disabled.enabled = false;
        scheduler.upsert(&disabled, now);
        assert!(scheduler.is_empty());
    }

    fn series(ttl: u8, answered: bool, is_destination: bool) -> HopSeries {
        HopSeries {
            ttl,
            address: answered.then_some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, ttl))),
            rtts_ms: vec![answered.then_some(1.0)],
            is_destination,
        }
    }

    #[test]
    fn ttl_sweep_windows_and_cutoffs() {
        let sweep = TtlSweep {
            max_hops: 30,
            window: 4,
            silent_cutoff: 4,
        };
        assert_eq!(sweep.next_window(&[]), Some(1..=4));
        let partial: Vec<_> = (1..=4).map(|ttl| series(ttl, ttl <= 2, false)).collect();
        assert_eq!(sweep.next_window(&partial), Some(5..=8));
        let silent_tail: Vec<_> = (1..=6).map(|ttl| series(ttl, ttl <= 2, false)).collect();
        assert_eq!(sweep.next_window(&silent_tail), None);
        let all_silent: Vec<_> = (1..=12).map(|ttl| series(ttl, false, false)).collect();
        assert_eq!(sweep.next_window(&all_silent), Some(13..=16));
        let reached = vec![series(1, true, false), series(2, true, true)];
        assert_eq!(sweep.next_window(&reached), None);
        let finished = TtlSweep::finish(vec![
            series(3, true, true),
            series(1, true, false),
            series(4, true, true),
            series(2, false, false),
        ]);
        assert_eq!(
            finished.iter().map(|hop| hop.ttl).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[tokio::test]
    async fn ttl_sweep_stops_at_destination() {
        let sweep = TtlSweep {
            max_hops: 30,
            window: 4,
            silent_cutoff: 8,
        };
        let hops = sweep
            .run(|ttl| async move { Ok(series(ttl, ttl != 2, ttl >= 6)) })
            .await
            .unwrap();
        assert_eq!(hops.len(), 6);
        assert!(hops[5].is_destination);
        assert!(hops[1].address.is_none());
    }
}
