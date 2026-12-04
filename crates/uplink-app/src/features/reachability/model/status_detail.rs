//! Tooltip text explaining a target's current state, rebuilt from the agent's degrade rules.

use time::UtcOffset;
use uplink_proto::reachability::{TargetState, TargetStatus};

use crate::features::installs::lib::calendar::format_time;

/// Why the target is in its current state, one line per reason.
pub fn status_detail(status: &TargetStatus, offset: UtcOffset) -> String {
    let Some(run) = &status.last_run else {
        return "No runs yet".to_owned();
    };
    let thresholds = &status.target.thresholds;
    let mut lines = Vec::new();

    if status.consecutive_failures > 0 {
        lines.push(format!(
            "{} consecutive failures (down at {})",
            status.consecutive_failures, thresholds.consecutive_failures
        ));
    }
    if let Some(failure) = &run.failure {
        lines.push(format!("last check failed: {}", failure.message));
    } else {
        if let (Some(limit), Some(rtt)) = (thresholds.latency_ms, run.ping.rtt_avg_ms) {
            if rtt > limit {
                lines.push(format!("latency {rtt:.0} ms (threshold {limit:.0} ms)"));
            }
        }
        let loss = run.ping.loss_pct;
        if let Some(limit) = thresholds.loss_pct {
            if loss > 0.0 && loss >= limit {
                lines.push(format!("packet loss {loss:.0}% (threshold {limit:.0}%)"));
            }
        }
    }

    let mut text = match (status.state, lines.is_empty()) {
        (TargetState::Degraded, false) => format!("Degraded: {}", lines.join("; ")),
        (TargetState::Down, false) => format!("Down: {}", lines.join("; ")),
        (_, false) => lines.join("; "),
        (TargetState::Degraded, true) => "Degraded".to_owned(),
        (TargetState::Down, true) => "Down".to_owned(),
        (TargetState::Up, true) => "Up, within thresholds".to_owned(),
        (TargetState::Unknown, true) => "Unknown".to_owned(),
    };
    text.push_str(&format!(
        "\nLast run {}",
        format_time(run.finished_unix_ms, offset)
    ));
    text.push_str("\nDouble-click to edit");
    text
}
