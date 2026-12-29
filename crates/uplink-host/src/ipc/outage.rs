//! Tracks agent connection outages so a restored connection can tell the
//! agent about the gap it could not observe itself.

use uplink_proto::agent::{ConnectionLossReason, ConnectionLossReport};
use uplink_proto::client::ConnectionStatus;

/// Outages shorter than this are reconnect flaps, not worth reporting.
const MIN_OUTAGE_MS: i64 = 10_000;

#[derive(Debug)]
struct Outage {
    lost_at_ms: i64,
    last_error: Option<String>,
    access_denied: bool,
}

/// Picks the connection problems worth a log line: each one once, however often it is retried.
#[derive(Debug, Default)]
pub struct ProblemLog {
    last: Option<String>,
}

impl ProblemLog {
    pub fn observe(&mut self, status: &ConnectionStatus) -> Option<String> {
        let problem = match status {
            ConnectionStatus::Connected { .. } => {
                self.last = None;
                return None;
            }
            ConnectionStatus::Connecting { .. } => return None,
            ConnectionStatus::Disconnected {
                access_denied: true,
                ..
            } => "no access to the service",
            ConnectionStatus::Disconnected { last_error, .. } => {
                last_error.as_deref().unwrap_or("not connected")
            }
        };
        if self.last.as_deref() == Some(problem) {
            return None;
        }
        self.last = Some(problem.to_owned());
        self.last.clone()
    }
}

/// Turns connection status transitions into at most one report per outage.
#[derive(Debug, Default)]
pub struct OutageTracker {
    ever_connected: bool,
    outage: Option<Outage>,
}

impl OutageTracker {
    /// Feeds the next status with the wall clock (Unix ms) it was observed at.
    /// Returns a report when the status restores a connection that was lost
    /// for long enough.
    pub fn observe(
        &mut self,
        status: &ConnectionStatus,
        now_ms: i64,
    ) -> Option<ConnectionLossReport> {
        match status {
            ConnectionStatus::Connected { .. } => {
                self.ever_connected = true;
                let outage = self.outage.take()?;
                if now_ms - outage.lost_at_ms < MIN_OUTAGE_MS {
                    return None;
                }
                Some(ConnectionLossReport {
                    lost_at_ms: outage.lost_at_ms,
                    restored_at_ms: now_ms,
                    reason: Self::reason(outage.last_error.as_deref(), outage.access_denied),
                })
            }
            ConnectionStatus::Connecting { .. } => {
                self.begin(now_ms);
                None
            }
            ConnectionStatus::Disconnected {
                last_error,
                access_denied,
                ..
            } => {
                if let Some(outage) = self.begin(now_ms) {
                    if last_error.is_some() {
                        outage.last_error.clone_from(last_error);
                    }
                    outage.access_denied = *access_denied;
                }
                None
            }
        }
    }

    /// Starts an outage on the first non-connected status after a connection.
    fn begin(&mut self, now_ms: i64) -> Option<&mut Outage> {
        if !self.ever_connected {
            return None;
        }
        Some(self.outage.get_or_insert(Outage {
            lost_at_ms: now_ms,
            last_error: None,
            access_denied: false,
        }))
    }

    fn reason(last_error: Option<&str>, access_denied: bool) -> ConnectionLossReason {
        if access_denied {
            return ConnectionLossReason::AccessDenied;
        }
        let error = last_error.unwrap_or_default().to_ascii_lowercase();
        if error.contains("timed out") {
            ConnectionLossReason::Timeout
        } else if error.contains("handshake") || error.contains("protocol") {
            ConnectionLossReason::HandshakeFailed
        } else if error.contains("closed") {
            ConnectionLossReason::Closed
        } else {
            ConnectionLossReason::Other
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> ConnectionStatus {
        ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "0.1.0".into(),
        }
    }

    fn disconnected(error: Option<&str>, access_denied: bool) -> ConnectionStatus {
        ConnectionStatus::Disconnected {
            last_error: error.map(str::to_string),
            access_denied,
            retry_in_ms: 1_000,
        }
    }

    #[test]
    fn first_connect_is_not_reported() {
        let mut tracker = OutageTracker::default();
        assert!(tracker
            .observe(&ConnectionStatus::Connecting { attempt: 1 }, 0)
            .is_none());
        assert!(tracker
            .observe(&disconnected(Some("transport error"), false), 20_000)
            .is_none());
        assert!(tracker.observe(&connected(), 60_000).is_none());
    }

    #[test]
    fn short_flap_is_ignored() {
        let mut tracker = OutageTracker::default();
        tracker.observe(&connected(), 0);
        tracker.observe(&disconnected(None, false), 1_000);
        assert!(tracker.observe(&connected(), 9_000).is_none());
    }

    #[test]
    fn lost_and_restored_reports_once_with_reason() {
        let mut tracker = OutageTracker::default();
        tracker.observe(&connected(), 0);
        tracker.observe(
            &disconnected(Some("connection to the agent closed"), false),
            5_000,
        );
        tracker.observe(&ConnectionStatus::Connecting { attempt: 1 }, 6_000);
        tracker.observe(
            &disconnected(Some("timed out waiting for the agent"), false),
            7_000,
        );
        let report = tracker.observe(&connected(), 40_000).expect("report");
        assert_eq!(report.lost_at_ms, 5_000);
        assert_eq!(report.restored_at_ms, 40_000);
        assert_eq!(report.reason, ConnectionLossReason::Timeout);
        assert!(tracker.observe(&connected(), 50_000).is_none());
    }

    #[test]
    fn each_connection_problem_is_logged_once() {
        let mut log = ProblemLog::default();
        let refused = disconnected(Some("refused"), false);
        let connecting = ConnectionStatus::Connecting { attempt: 2 };
        assert_eq!(log.observe(&refused).as_deref(), Some("refused"));
        assert_eq!(log.observe(&connecting), None);
        assert_eq!(log.observe(&refused), None);
        assert_eq!(
            log.observe(&disconnected(Some("denied"), true)).as_deref(),
            Some("no access to the service")
        );
        assert_eq!(log.observe(&connected()), None);
        assert_eq!(log.observe(&refused).as_deref(), Some("refused"));
    }

    #[test]
    fn access_denied_wins_over_error_text() {
        let mut tracker = OutageTracker::default();
        tracker.observe(&connected(), 0);
        tracker.observe(&disconnected(Some("transport error: denied"), true), 1_000);
        let report = tracker.observe(&connected(), 30_000).expect("report");
        assert_eq!(report.reason, ConnectionLossReason::AccessDenied);
    }

    #[test]
    fn unknown_error_maps_to_other() {
        assert_eq!(
            OutageTracker::reason(None, false),
            ConnectionLossReason::Other
        );
        assert_eq!(
            OutageTracker::reason(Some("protocol violation: x"), false),
            ConnectionLossReason::HandshakeFailed
        );
    }
}
