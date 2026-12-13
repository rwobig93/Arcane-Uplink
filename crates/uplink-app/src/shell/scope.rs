//! In-app navigation payloads: what a screen should be narrowed to when another screen sends
//! the user there.

use crate::features::network::HistoryScope;
use crate::features::reachability::IncidentLink;
use crate::features::{installs, network, reachability, FeatureMessage};

/// What the target screen of a navigation should be scoped to.
///
/// A scope only exists inside one process: `--route` and the single-instance socket carry a
/// route and tab, never a scope. Append new variants at the end and give each an arm in
/// [`scope_message`]; the owning feature receives it as an ordinary message.
#[derive(Debug, Clone, PartialEq)]
pub enum RouteScope {
    /// Software timeline narrowed to one package, centred on `at_unix_ms` when known.
    InstallsPackage {
        key: String,
        at_unix_ms: Option<i64>,
    },
    /// Reachability incident dialog opened on one incident.
    ReachabilityIncident(IncidentLink),
    /// Network history opened on one app or service.
    NetworkHistory(HistoryScope),
    /// Reachability hop dialog opened on one hop of the selected target.
    ReachabilityHop {
        ttl: u8,
        address: Option<std::net::IpAddr>,
    },
    /// Reachability history charts narrowed to one hop of the selected target.
    ReachabilityHopHistory {
        ttl: u8,
        address: Option<std::net::IpAddr>,
    },
}

/// The feature message that applies `scope` on the screen it was sent to.
pub fn scope_message(scope: RouteScope) -> FeatureMessage {
    match scope {
        RouteScope::InstallsPackage { key, at_unix_ms } => {
            FeatureMessage::Installs(installs::Message::ShowScope { key, at_unix_ms })
        }
        RouteScope::ReachabilityIncident(link) => {
            FeatureMessage::Reachability(reachability::Message::OpenIncident(link))
        }
        RouteScope::NetworkHistory(scope) => {
            FeatureMessage::Network(network::Message::OpenHistory(scope))
        }
        RouteScope::ReachabilityHop { ttl, address } => {
            FeatureMessage::Reachability(reachability::Message::OpenHop(ttl, address))
        }
        RouteScope::ReachabilityHopHistory { ttl, address } => {
            FeatureMessage::Reachability(reachability::Message::ShowHopHistory(ttl, address))
        }
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::reachability::ReachabilityEventKind;

    use super::*;

    #[test]
    fn a_history_scope_opens_the_network_history_on_that_app() {
        let scope = HistoryScope {
            app_identity_id: "a".into(),
            display_name: "Alpha".into(),
        };
        match scope_message(RouteScope::NetworkHistory(scope.clone())) {
            FeatureMessage::Network(network::Message::OpenHistory(opened)) => {
                assert_eq!(opened, scope);
            }
            other => panic!("unexpected message {other:?}"),
        }
    }

    #[test]
    fn an_incident_scope_opens_that_incident_on_the_reachability_screen() {
        let link = IncidentLink {
            kind: ReachabilityEventKind::EndpointDown,
            target_id: "t".into(),
            ts_unix_ms: 7,
        };
        match scope_message(RouteScope::ReachabilityIncident(link.clone())) {
            FeatureMessage::Reachability(reachability::Message::OpenIncident(opened)) => {
                assert_eq!(opened, link);
            }
            other => panic!("unexpected message {other:?}"),
        }
    }
}
