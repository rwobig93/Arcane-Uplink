//! `events` pillar: the unified event log engine.
//!
//! - [`sink`] - [`EventSink`], the non-blocking producer handle sources emit
//!   [`EventDraft`]s into.
//! - [`adapters`], [`adapters_updates`], [`adapters_service`] - map existing
//!   pillar signals, alert firings, agent version changes and agent lifecycle
//!   transitions to drafts; [`adapters_actions`] maps finished entity
//!   actions.
//! - [`health_sources`] - the events pipeline's own health, for the monitor.
//! - [`hub`] - [`EventsHub`]: applies the per-kind settings, dedups,
//!   persists, publishes and routes each draft; owns the settings and the
//!   system-file watch channel.
//! - [`service_health`] - [`service_health::ServiceHealthMonitor`]: polls
//!   component health and reports lasting degraded and recovered states.
//! - [`throughput`] -[`throughput::ThroughputWatchFeed`], the network
//!   throughput threshold handed to the network collectors.
//! - [`routing`] - what each criticality does beyond the stored row:
//!   `Alert` raises a built-in alert through [`routing::BuiltinAlerts`].
//! - [`service`] - [`EventsService`], the pillar over IPC, with read state
//!   scoped to the calling user ([`UserKey`]).

pub mod adapters;
pub mod adapters_actions;
pub mod adapters_service;
pub mod adapters_updates;
pub mod health_sources;
pub mod hub;
pub mod names;
pub mod routing;
pub mod service;
pub mod service_health;
pub mod sink;
pub mod throughput;

use std::fmt;

use uplink_proto::transport::PeerCredentials;

pub use hub::{EventsHub, EventsHubDeps};
pub use service::EventsService;
pub use sink::{EventDraft, EventSink};

/// Identity read state is stored under: `win:<user SID>` or `unix:<uid>`,
/// taken from the OS credentials of the IPC peer, never from the request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UserKey(String);

impl UserKey {
    pub fn of(peer: &PeerCredentials) -> Self {
        Self(match peer {
            PeerCredentials::Windows(peer) => format!("win:{}", peer.user_sid),
            PeerCredentials::Unix(peer) => format!("unix:{}", peer.uid),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for UserKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::transport::{UnixPeer, WindowsPeer};

    use super::*;

    #[test]
    fn user_keys_come_from_the_peer_identity() {
        let windows = PeerCredentials::Windows(WindowsPeer {
            pid: 1,
            user_sid: "S-1-5-21-1-1001".into(),
            is_local_system: false,
            is_elevated_admin: true,
            is_interactive: true,
        });
        let unix = PeerCredentials::Unix(UnixPeer {
            pid: Some(1),
            uid: 1000,
            gid: 1000,
            process_start_time: None,
        });
        assert_eq!(UserKey::of(&windows).as_str(), "win:S-1-5-21-1-1001");
        assert_eq!(UserKey::of(&unix).to_string(), "unix:1000");
    }
}
