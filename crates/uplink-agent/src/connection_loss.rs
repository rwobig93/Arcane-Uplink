//! Admission of app-reported connection outages (`ReportConnectionLoss`).
//!
//! Any interactive caller may send a report, so the agent bounds what one can
//! make it record: times are clamped to a plausible outage, accepted reports
//! are spaced and capped per hour, and several apps reporting the same outage
//! produce one event. The reporting user is never stored.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use uplink_proto::agent::{ConnectionLossReason, ConnectionLossReport};
use uplink_proto::error::{ErrorCode, RemoteError};

/// Longest outage a report can describe; an earlier `lost_at` is moved up.
pub const MAX_OUTAGE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Least time between two accepted reports.
pub const MIN_REPORT_SPACING: Duration = Duration::from_secs(30);
/// Most accepted reports in any [`REPORT_WINDOW`].
pub const MAX_REPORTS_PER_WINDOW: usize = 6;
pub const REPORT_WINDOW: Duration = Duration::from_secs(60 * 60);
/// Reports whose `lost_at` lies this close to an accepted one describe the
/// same outage seen by another app.
pub const SAME_OUTAGE_MS: i64 = 30_000;

/// An accepted outage after clamping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionOutage {
    pub lost_at_ms: i64,
    pub restored_at_ms: i64,
    pub reason: ConnectionLossReason,
}

impl ConnectionOutage {
    pub fn duration_ms(&self) -> i64 {
        self.restored_at_ms - self.lost_at_ms
    }
}

/// What the gate decided about a well-formed report within the rate limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Accept(ConnectionOutage),
    /// Another app already reported this outage.
    Duplicate,
    /// The outage began before this agent started, so the agent's own
    /// lifecycle events already cover it.
    BeforeStart,
}

#[derive(Debug, Clone, Copy)]
struct Accepted {
    at: Instant,
    lost_at_ms: i64,
}

#[derive(Debug, Default)]
pub struct ConnectionLossGate {
    /// Oldest first; holds the last [`REPORT_WINDOW`] plus always the newest.
    accepted: Mutex<VecDeque<Accepted>>,
}

impl ConnectionLossGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// `now_ms` is the agent's wall clock, `now` the monotonic clock used for
    /// the rate limit (immune to wall clock changes) and `started_at_ms` the
    /// agent's start time. A malformed report is `BadRequest` and one over the
    /// rate limit `ResourceExhausted`; neither is recorded.
    pub fn admit(
        &self,
        report: ConnectionLossReport,
        now_ms: i64,
        now: Instant,
        started_at_ms: i64,
    ) -> Result<Admission, RemoteError> {
        if report.lost_at_ms > report.restored_at_ms {
            return Err(RemoteError::new(
                ErrorCode::BadRequest,
                "a connection cannot be restored before it was lost",
            ));
        }
        let outage = Self::clamp(report, now_ms);
        if outage.lost_at_ms < started_at_ms {
            return Ok(Admission::BeforeStart);
        }

        let mut accepted = self
            .accepted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while accepted.len() > 1
            && accepted
                .front()
                .is_some_and(|entry| now.saturating_duration_since(entry.at) >= REPORT_WINDOW)
        {
            accepted.pop_front();
        }
        // Checked against every held report, not only the newest, so a late
        // duplicate of an earlier outage is still caught after a newer one.
        if accepted
            .iter()
            .any(|entry| entry.lost_at_ms.abs_diff(outage.lost_at_ms) < SAME_OUTAGE_MS as u64)
        {
            return Ok(Admission::Duplicate);
        }
        let spaced = accepted
            .back()
            .is_none_or(|last| now.saturating_duration_since(last.at) >= MIN_REPORT_SPACING);
        let in_window = accepted
            .iter()
            .filter(|entry| now.saturating_duration_since(entry.at) < REPORT_WINDOW)
            .count();
        if !spaced || in_window >= MAX_REPORTS_PER_WINDOW {
            return Err(RemoteError::new(
                ErrorCode::ResourceExhausted,
                "too many connection loss reports; try again later",
            ));
        }
        accepted.push_back(Accepted {
            at: now,
            lost_at_ms: outage.lost_at_ms,
        });
        Ok(Admission::Accept(outage))
    }

    /// `restored <= now`, `lost <= restored` and at most [`MAX_OUTAGE_MS`]
    /// apart.
    fn clamp(report: ConnectionLossReport, now_ms: i64) -> ConnectionOutage {
        let restored_at_ms = report.restored_at_ms.min(now_ms);
        let lost_at_ms = report
            .lost_at_ms
            .min(restored_at_ms)
            .max(restored_at_ms.saturating_sub(MAX_OUTAGE_MS));
        ConnectionOutage {
            lost_at_ms,
            restored_at_ms,
            reason: report.reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_MS: i64 = 1_800_000_000_000;
    const STARTED_MS: i64 = NOW_MS - 24 * 60 * 60 * 1000;

    fn report(lost_at_ms: i64, restored_at_ms: i64) -> ConnectionLossReport {
        ConnectionLossReport {
            lost_at_ms,
            restored_at_ms,
            reason: ConnectionLossReason::Timeout,
        }
    }

    fn accepted(admission: Result<Admission, RemoteError>) -> ConnectionOutage {
        match admission {
            Ok(Admission::Accept(outage)) => outage,
            other => panic!("expected an accepted outage, got {other:?}"),
        }
    }

    #[test]
    fn a_plausible_report_is_accepted_unchanged() {
        let gate = ConnectionLossGate::new();
        let outage = accepted(gate.admit(
            report(NOW_MS - 60_000, NOW_MS - 1_000),
            NOW_MS,
            Instant::now(),
            STARTED_MS,
        ));
        assert_eq!(outage.lost_at_ms, NOW_MS - 60_000);
        assert_eq!(outage.restored_at_ms, NOW_MS - 1_000);
        assert_eq!(outage.duration_ms(), 59_000);
        assert_eq!(outage.reason, ConnectionLossReason::Timeout);
    }

    #[test]
    fn lost_after_restored_is_a_bad_request() {
        let gate = ConnectionLossGate::new();
        let err = gate
            .admit(
                report(NOW_MS, NOW_MS - 1),
                NOW_MS,
                Instant::now(),
                STARTED_MS,
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        // Nothing was recorded, so a valid report right after is accepted.
        accepted(gate.admit(
            report(NOW_MS - 60_000, NOW_MS),
            NOW_MS,
            Instant::now(),
            STARTED_MS,
        ));
    }

    #[test]
    fn a_future_restore_is_clamped_to_now() {
        let gate = ConnectionLossGate::new();
        let outage = accepted(gate.admit(
            report(NOW_MS - 60_000, NOW_MS + 3_600_000),
            NOW_MS,
            Instant::now(),
            STARTED_MS,
        ));
        assert_eq!(outage.restored_at_ms, NOW_MS);
        assert_eq!(outage.duration_ms(), 60_000);
    }

    #[test]
    fn an_outage_entirely_in_the_future_collapses_to_now() {
        let gate = ConnectionLossGate::new();
        let outage = accepted(gate.admit(
            report(NOW_MS + 1_000, NOW_MS + 2_000),
            NOW_MS,
            Instant::now(),
            STARTED_MS,
        ));
        assert_eq!(outage.lost_at_ms, NOW_MS);
        assert_eq!(outage.restored_at_ms, NOW_MS);
        assert_eq!(outage.duration_ms(), 0);
    }

    #[test]
    fn an_outage_is_capped_at_thirty_days() {
        let gate = ConnectionLossGate::new();
        let outage =
            accepted(gate.admit(report(i64::MIN, NOW_MS), NOW_MS, Instant::now(), i64::MIN));
        assert_eq!(outage.duration_ms(), MAX_OUTAGE_MS);
        assert_eq!(outage.lost_at_ms, NOW_MS - MAX_OUTAGE_MS);
    }

    #[test]
    fn an_outage_that_began_before_the_agent_started_is_suppressed() {
        let gate = ConnectionLossGate::new();
        let admission = gate
            .admit(
                report(STARTED_MS - 1, STARTED_MS + 5_000),
                NOW_MS,
                Instant::now(),
                STARTED_MS,
            )
            .unwrap();
        assert_eq!(admission, Admission::BeforeStart);
        // Suppressed reports use none of the rate limit.
        accepted(gate.admit(
            report(STARTED_MS, STARTED_MS + 5_000),
            NOW_MS,
            Instant::now(),
            STARTED_MS,
        ));
    }

    #[test]
    fn several_apps_reporting_one_outage_record_it_once() {
        let gate = ConnectionLossGate::new();
        let base = Instant::now();
        let lost = NOW_MS - 120_000;
        accepted(gate.admit(report(lost, NOW_MS - 1_000), NOW_MS, base, STARTED_MS));
        // A second app noticed the loss a few seconds later and reconnected
        // after a longer back-off.
        let late = base + Duration::from_secs(90);
        assert_eq!(
            gate.admit(
                report(lost + 4_000, NOW_MS + 89_000),
                NOW_MS + 90_000,
                late,
                STARTED_MS
            )
            .unwrap(),
            Admission::Duplicate
        );
        assert_eq!(
            gate.admit(
                report(lost - (SAME_OUTAGE_MS - 1), NOW_MS),
                NOW_MS + 90_000,
                late,
                STARTED_MS
            )
            .unwrap(),
            Admission::Duplicate
        );
        // 30 s apart is a different outage.
        accepted(gate.admit(
            report(lost + SAME_OUTAGE_MS, NOW_MS + 89_000),
            NOW_MS + 90_000,
            late,
            STARTED_MS,
        ));
    }

    #[test]
    fn a_late_duplicate_of_an_earlier_outage_is_still_caught() {
        let gate = ConnectionLossGate::new();
        let base = Instant::now();
        let first = NOW_MS - 600_000;
        let second = NOW_MS - 300_000;
        accepted(gate.admit(report(first, first + 20_000), NOW_MS, base, STARTED_MS));
        accepted(gate.admit(
            report(second, second + 20_000),
            NOW_MS + 60_000,
            base + Duration::from_secs(60),
            STARTED_MS,
        ));
        assert_eq!(
            gate.admit(
                report(first + 2_000, first + 25_000),
                NOW_MS + 120_000,
                base + Duration::from_secs(120),
                STARTED_MS
            )
            .unwrap(),
            Admission::Duplicate
        );
    }

    #[test]
    fn accepted_reports_are_spaced_by_thirty_seconds() {
        let gate = ConnectionLossGate::new();
        let base = Instant::now();
        accepted(gate.admit(
            report(NOW_MS - 600_000, NOW_MS - 590_000),
            NOW_MS,
            base,
            STARTED_MS,
        ));
        let err = gate
            .admit(
                report(NOW_MS - 300_000, NOW_MS - 290_000),
                NOW_MS,
                base + MIN_REPORT_SPACING - Duration::from_millis(1),
                STARTED_MS,
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ResourceExhausted);
        accepted(gate.admit(
            report(NOW_MS - 300_000, NOW_MS - 290_000),
            NOW_MS,
            base + MIN_REPORT_SPACING,
            STARTED_MS,
        ));
    }

    #[test]
    fn at_most_six_reports_are_accepted_per_hour() {
        let gate = ConnectionLossGate::new();
        let base = Instant::now();
        let step = Duration::from_secs(60);
        let lost = |n: u32| NOW_MS - 3_600_000 + i64::from(n) * 120_000;
        for n in 0..6 {
            accepted(gate.admit(
                report(lost(n), lost(n) + 10_000),
                NOW_MS,
                base + step * n,
                STARTED_MS,
            ));
        }
        let err = gate
            .admit(
                report(lost(6), lost(6) + 10_000),
                NOW_MS,
                base + step * 6,
                STARTED_MS,
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ResourceExhausted);
        // Once the first report is an hour old, there is room for one more.
        let err = gate
            .admit(
                report(lost(6), lost(6) + 10_000),
                NOW_MS,
                base + REPORT_WINDOW - Duration::from_millis(1),
                STARTED_MS,
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ResourceExhausted);
        accepted(gate.admit(
            report(lost(6), lost(6) + 10_000),
            NOW_MS,
            base + REPORT_WINDOW,
            STARTED_MS,
        ));
    }
}
