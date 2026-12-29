//! Text of the dynamic tray menu entries.

use uplink_proto::agent::AgentStatus;
use uplink_proto::client::ConnectionStatus;

/// Connection state as shown in the quick-stats line: a reduced projection of
/// [`ConnectionStatus`] since the tray only needs connected, connecting or disconnected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    Connecting,
    Connected,
    Disconnected,
}

impl ConnState {
    pub fn of(status: &ConnectionStatus) -> Self {
        match status {
            ConnectionStatus::Connecting { .. } => Self::Connecting,
            ConnectionStatus::Connected { .. } => Self::Connected,
            ConnectionStatus::Disconnected { .. } => Self::Disconnected,
        }
    }
}

/// Collector totals from an agent status. Only faults count as degraded: `Starting` is a
/// collector warming up and `Unsupported` is a limitation of this computer.
pub fn collector_counts(agent: Option<&AgentStatus>) -> (usize, usize) {
    let Some(agent) = agent else {
        return (0, 0);
    };
    let degraded = agent
        .collectors
        .iter()
        .filter(|c| c.health.is_fault())
        .count();
    (agent.collectors.len(), degraded)
}

/// Tray entry that hides or shows every widget window.
pub fn widgets_toggle_text(hidden: bool) -> &'static str {
    if hidden {
        "Show widgets"
    } else {
        "Hide widgets"
    }
}

/// Two-line quick stats: the service connection, then how many monitors run. `sandboxed`: a
/// Flatpak, which shows nothing without the service and so has no limited mode.
pub fn format_quick_stats(
    conn: ConnState,
    sandboxed: bool,
    collectors_total: usize,
    collectors_degraded: usize,
) -> String {
    match conn {
        ConnState::Connecting => "Service: connecting...\nChecking monitors".to_string(),
        ConnState::Disconnected if sandboxed => {
            "Service: not connected\nNo data without it".to_string()
        }
        ConnState::Disconnected => "Service: not connected\nLimited mode".to_string(),
        ConnState::Connected if collectors_total == 0 => {
            "Service: connected\nNo monitors running".to_string()
        }
        ConnState::Connected => {
            let noun = if collectors_total == 1 {
                "monitor"
            } else {
                "monitors"
            };
            let detail = match collectors_degraded {
                0 => format!("{collectors_total} {noun} running"),
                1 => format!("1 of {collectors_total} {noun} has a problem"),
                n => format!("{n} of {collectors_total} {noun} have a problem"),
            };
            format!("Service: connected\n{detail}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widgets_toggle_offers_the_opposite_of_the_current_state() {
        assert_eq!(widgets_toggle_text(false), "Hide widgets");
        assert_eq!(widgets_toggle_text(true), "Show widgets");
    }

    #[test]
    fn quick_stats_text_reflects_connection_state() {
        assert_eq!(
            format_quick_stats(ConnState::Connecting, false, 0, 0),
            "Service: connecting...\nChecking monitors"
        );
        assert_eq!(
            format_quick_stats(ConnState::Disconnected, false, 0, 0),
            "Service: not connected\nLimited mode"
        );
        assert_eq!(
            format_quick_stats(ConnState::Disconnected, true, 0, 0),
            "Service: not connected\nNo data without it"
        );
        assert_eq!(
            format_quick_stats(ConnState::Connected, false, 0, 0),
            "Service: connected\nNo monitors running"
        );
    }

    #[test]
    fn quick_stats_text_counts_monitors_with_problems() {
        assert_eq!(
            format_quick_stats(ConnState::Connected, false, 1, 0),
            "Service: connected\n1 monitor running"
        );
        assert_eq!(
            format_quick_stats(ConnState::Connected, false, 3, 0),
            "Service: connected\n3 monitors running"
        );
        assert_eq!(
            format_quick_stats(ConnState::Connected, false, 3, 1),
            "Service: connected\n1 of 3 monitors has a problem"
        );
        assert_eq!(
            format_quick_stats(ConnState::Connected, false, 3, 2),
            "Service: connected\n2 of 3 monitors have a problem"
        );
    }

    #[test]
    fn only_faulty_collectors_count_as_problems() {
        use uplink_core::collector::{CollectorHealth, PrivilegeMode};
        use uplink_proto::agent::CollectorStatus;

        let collector = |health| CollectorStatus {
            name: "c".into(),
            health,
        };
        let status = AgentStatus {
            agent_version: "1.0.0".into(),
            protocol_version: 2,
            uptime_secs: 1,
            privilege_mode: PrivilegeMode::Privileged,
            paused: false,
            collectors: vec![
                collector(CollectorHealth::Healthy),
                collector(CollectorHealth::Starting),
                collector(CollectorHealth::unsupported("no eBPF")),
                collector(CollectorHealth::Degraded {
                    reason: "store refused the batch".into(),
                }),
            ],
        };
        assert_eq!(collector_counts(Some(&status)), (4, 1));
    }
}
