//! Text of the dynamic tray menu entries.

use uplink_core::collector::CollectorHealth;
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

/// Collector totals from an agent status. `Starting` is a collector warming up, not a failure,
/// so it does not count as degraded.
pub fn collector_counts(agent: Option<&AgentStatus>) -> (usize, usize) {
    let Some(agent) = agent else {
        return (0, 0);
    };
    let degraded = agent
        .collectors
        .iter()
        .filter(|c| {
            !matches!(
                c.health,
                CollectorHealth::Healthy | CollectorHealth::Starting
            )
        })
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

/// Two-line quick stats: the service connection, then the collector summary.
pub fn format_quick_stats(
    conn: ConnState,
    collectors_total: usize,
    collectors_degraded: usize,
) -> String {
    match conn {
        ConnState::Connecting => "Service: connecting...\nCollectors: checking".to_string(),
        ConnState::Disconnected => "Service: disconnected\nLimited mode".to_string(),
        ConnState::Connected if collectors_total == 0 => {
            "Service: connected\nNo collectors running".to_string()
        }
        ConnState::Connected => {
            let noun = if collectors_total == 1 {
                "collector"
            } else {
                "collectors"
            };
            format!(
                "Service: connected\n{collectors_total} {noun} ({collectors_degraded} degraded)"
            )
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
            format_quick_stats(ConnState::Connecting, 0, 0),
            "Service: connecting...\nCollectors: checking"
        );
        assert_eq!(
            format_quick_stats(ConnState::Disconnected, 0, 0),
            "Service: disconnected\nLimited mode"
        );
        assert_eq!(
            format_quick_stats(ConnState::Connected, 0, 0),
            "Service: connected\nNo collectors running"
        );
    }

    #[test]
    fn quick_stats_text_pluralises_collector_counts() {
        assert_eq!(
            format_quick_stats(ConnState::Connected, 1, 0),
            "Service: connected\n1 collector (0 degraded)"
        );
        assert_eq!(
            format_quick_stats(ConnState::Connected, 3, 1),
            "Service: connected\n3 collectors (1 degraded)"
        );
    }
}
