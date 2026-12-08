//! Automatic source selection and health reporting.
//!
//! - `PrivilegeMode::Degraded` (UI without agent) always uses the connection
//!   tables. It never starts ETW: ferrisetw stops any existing session with
//!   the same name on start, which would kill a running agent's session.
//! - `PrivilegeMode::Privileged` probes by starting the ETW session; if that
//!   fails (access denied, provider error) it falls back to the tables and
//!   carries the failure as the degraded reason.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use uplink_core::collector::{CollectorHealth, PrivilegeMode};
use uplink_proto::network::{CollectionMode, NetworkCapabilities};

use super::etw::SESSION_NAME;
use crate::error::SourceError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// ETW Kernel-Network + DNS-Client real-time session.
    Etw,
    /// `GetExtendedTcpTable`/`GetExtendedUdpTable` snapshots.
    ConnectionTable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub kind: SourceKind,
    pub degraded_reason: Option<String>,
}

/// Decides which flow source to run and why.
#[derive(Debug, Clone, Copy, Default)]
pub struct SourceSelector;

impl SourceSelector {
    pub const UNPRIVILEGED_REASON: &'static str =
        "connections only: running without the privileged agent (no byte counts)";

    /// First choice for a privilege mode, before any probe.
    pub fn initial(&self, mode: PrivilegeMode) -> Selection {
        match mode {
            PrivilegeMode::Privileged => Selection {
                kind: SourceKind::Etw,
                degraded_reason: None,
            },
            PrivilegeMode::Degraded => Selection {
                kind: SourceKind::ConnectionTable,
                degraded_reason: Some(Self::UNPRIVILEGED_REASON.to_string()),
            },
        }
    }

    /// Fallback after the ETW probe (session start) failed.
    pub fn after_etw_failure(&self, err: &SourceError) -> Selection {
        Selection {
            kind: SourceKind::ConnectionTable,
            degraded_reason: Some(format!(
                "connections only: ETW session '{SESSION_NAME}' unavailable ({err})"
            )),
        }
    }

    /// Collector health derived from capabilities and the pump's notes. Loss
    /// counters reach the reason only through the windowed notes, so a past
    /// burst does not keep the collector degraded.
    pub fn health(&self, caps: &NetworkCapabilities, extra: Option<&str>) -> CollectorHealth {
        let mut reasons: Vec<String> = Vec::new();
        if let Some(reason) = &caps.degraded_reason {
            reasons.push(reason.clone());
        }
        if let Some(extra) = extra {
            reasons.push(extra.to_string());
        }
        match caps.mode {
            CollectionMode::Unavailable => CollectorHealth::Unavailable {
                reason: reasons.join("; "),
            },
            _ if reasons.is_empty() => CollectorHealth::Healthy,
            _ => CollectorHealth::Degraded {
                reason: reasons.join("; "),
            },
        }
    }
}

/// Length of the window over which loss counters count towards health.
pub const LOSS_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Change of a monotonically growing total over a trailing window.
#[derive(Debug)]
struct RecentCounter {
    samples: VecDeque<(Instant, u64)>,
}

impl RecentCounter {
    fn new(now: Instant, baseline: u64) -> Self {
        Self {
            samples: VecDeque::from([(now, baseline)]),
        }
    }

    /// Records `total` and returns how much it grew within `window`. A total
    /// below the previous one (a counter reset) restarts the baseline.
    fn observe(&mut self, now: Instant, total: u64, window: Duration) -> u64 {
        if self.samples.back().is_some_and(|&(_, last)| total < last) {
            self.samples.clear();
        }
        self.samples.push_back((now, total));
        // Keep the newest sample at or before the window start as the baseline.
        while self.samples.len() > 1 && now.duration_since(self.samples[1].0) >= window {
            self.samples.pop_front();
        }
        let baseline = self.samples.front().map_or(total, |&(_, value)| value);
        total.saturating_sub(baseline)
    }
}

/// Lifetime loss totals read at one point in time.
#[derive(Debug, Clone, Copy, Default)]
pub struct LossTotals {
    pub queue_dropped: u64,
    pub events_lost: u64,
    pub flow_cap_dropped: u64,
    pub persist_errors: u64,
}

/// Loss counts within the trailing window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecentLossCounts {
    pub queue_dropped: u64,
    pub events_lost: u64,
    pub flow_cap_dropped: u64,
    pub persist_errors: u64,
}

impl RecentLossCounts {
    fn any(&self) -> bool {
        self.queue_dropped > 0
            || self.events_lost > 0
            || self.flow_cap_dropped > 0
            || self.persist_errors > 0
    }

    /// Health notes for the counters that grew within the window.
    pub fn notes(&self, last_persist_error: Option<&str>) -> Vec<String> {
        let span = format!("in the last {} min", LOSS_WINDOW.as_secs() / 60);
        let mut notes = Vec::new();
        if self.events_lost > 0 {
            notes.push(format!("ETW events lost {span}: {}", self.events_lost));
        }
        if self.queue_dropped > 0 {
            notes.push(format!(
                "events dropped {span} (queue full): {}",
                self.queue_dropped
            ));
        }
        if self.flow_cap_dropped > 0 {
            notes.push(format!(
                "events dropped {span} (flow cap): {}",
                self.flow_cap_dropped
            ));
        }
        if self.persist_errors > 0 {
            notes.push(format!(
                "persistence errors {span}: {} (last: {})",
                self.persist_errors,
                last_persist_error.unwrap_or("")
            ));
        }
        notes
    }
}

/// Tracks loss counters over [`LOSS_WINDOW`] so health reflects recent loss
/// instead of latching on the lifetime total.
#[derive(Debug)]
pub struct RecentLosses {
    window: Duration,
    queue: RecentCounter,
    lost: RecentCounter,
    cap: RecentCounter,
    persist: RecentCounter,
    last_warn: Option<Instant>,
}

impl RecentLosses {
    pub fn new(now: Instant, baseline: LossTotals) -> Self {
        Self::with_window(now, baseline, LOSS_WINDOW)
    }

    fn with_window(now: Instant, baseline: LossTotals, window: Duration) -> Self {
        Self {
            window,
            queue: RecentCounter::new(now, baseline.queue_dropped),
            lost: RecentCounter::new(now, baseline.events_lost),
            cap: RecentCounter::new(now, baseline.flow_cap_dropped),
            persist: RecentCounter::new(now, baseline.persist_errors),
            last_warn: None,
        }
    }

    /// Records the current totals and returns the counts within the window.
    /// Logs a warning at most once per window while losses continue.
    pub fn observe(&mut self, now: Instant, totals: LossTotals) -> RecentLossCounts {
        let counts = RecentLossCounts {
            queue_dropped: self.queue.observe(now, totals.queue_dropped, self.window),
            events_lost: self.lost.observe(now, totals.events_lost, self.window),
            flow_cap_dropped: self.cap.observe(now, totals.flow_cap_dropped, self.window),
            persist_errors: self
                .persist
                .observe(now, totals.persist_errors, self.window),
        };
        let due = self
            .last_warn
            .map_or(true, |at| now.duration_since(at) >= self.window);
        if counts.any() && due {
            self.last_warn = Some(now);
            tracing::warn!(
                window_secs = self.window.as_secs(),
                queue_dropped = counts.queue_dropped,
                events_lost = counts.events_lost,
                flow_cap_dropped = counts.flow_cap_dropped,
                persist_errors = counts.persist_errors,
                queue_dropped_total = totals.queue_dropped,
                events_lost_total = totals.events_lost,
                "network events lost within the window"
            );
        }
        counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Duration = Duration::from_secs(600);

    fn losses(now: Instant) -> RecentLosses {
        RecentLosses::with_window(now, LossTotals::default(), WINDOW)
    }

    #[test]
    fn drops_inside_the_window_degrade_with_the_windowed_count() {
        let start = Instant::now();
        let mut losses = losses(start);
        let counts = losses.observe(
            start + Duration::from_secs(5),
            LossTotals {
                queue_dropped: 40,
                ..LossTotals::default()
            },
        );
        assert_eq!(counts.queue_dropped, 40);
        let notes = counts.notes(None);
        assert_eq!(
            notes,
            vec!["events dropped in the last 10 min (queue full): 40"]
        );
    }

    #[test]
    fn health_returns_once_the_window_passes_without_new_drops() {
        let start = Instant::now();
        let mut losses = losses(start);
        let burst = LossTotals {
            queue_dropped: 977_228,
            events_lost: 12,
            ..LossTotals::default()
        };
        assert!(losses.observe(start + Duration::from_secs(1), burst).any());
        assert!(losses
            .observe(start + Duration::from_secs(300), burst)
            .any());
        let later = losses.observe(start + Duration::from_secs(1_000), burst);
        assert_eq!(later, RecentLossCounts::default());
        assert!(later.notes(None).is_empty());
    }

    #[test]
    fn continuous_drops_stay_limited_with_per_window_counts() {
        let start = Instant::now();
        let mut losses = losses(start);
        let mut total = 0;
        let mut counts = RecentLossCounts::default();
        for step in 1..=40u64 {
            total += 10;
            counts = losses.observe(
                start + Duration::from_secs(step * 60),
                LossTotals {
                    events_lost: total,
                    ..LossTotals::default()
                },
            );
        }
        assert_eq!(counts.events_lost, 100);
        assert_eq!(
            counts.notes(None),
            vec!["ETW events lost in the last 10 min: 100"]
        );
    }

    #[test]
    fn counter_reset_restarts_the_baseline() {
        let start = Instant::now();
        let mut losses = losses(start);
        let high = LossTotals {
            events_lost: 50,
            ..LossTotals::default()
        };
        losses.observe(start + Duration::from_secs(1), high);
        let counts = losses.observe(start + Duration::from_secs(2), LossTotals::default());
        assert_eq!(counts.events_lost, 0);
    }
}
