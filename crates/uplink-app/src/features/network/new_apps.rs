//! The "new app first seen" feed.

use std::collections::{HashSet, VecDeque};

use uplink_proto::network::ActivityEvent;

use crate::format::time::{format_time_of_day_at, LocalOffset};

const MAX_ENTRIES: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewApp {
    pub key: String,
    pub ts_unix_ms: i64,
    pub app: String,
    pub remote: String,
    pub transport: &'static str,
}

/// Newest first, capped, with duplicate deliveries of one event dropped.
#[derive(Debug, Default)]
pub struct NewAppFeed {
    entries: VecDeque<NewApp>,
    seen: HashSet<String>,
    /// Set while the fallback route cannot serve this feed, which needs the agent.
    degraded: Option<String>,
}

impl NewAppFeed {
    pub fn entries(&self) -> impl Iterator<Item = &NewApp> {
        self.entries.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn degraded(&self) -> Option<&str> {
        self.degraded.as_deref()
    }

    pub fn set_degraded(&mut self, reason: Option<String>) {
        self.degraded = reason;
    }

    pub fn on_activity(&mut self, event: &ActivityEvent) {
        let ActivityEvent::NewAppConnection {
            app,
            remote,
            transport,
            ts_unix_ms,
        } = event
        else {
            return;
        };
        self.degraded = None;
        let key = format!(
            "{}:{}:{}:{}",
            app.app_identity_id, remote.ip, remote.port, ts_unix_ms
        );
        if !self.seen.insert(key.clone()) {
            return;
        }
        self.entries.push_front(NewApp {
            key,
            ts_unix_ms: *ts_unix_ms,
            app: app.display_name.clone(),
            remote: format!("{}:{}", remote.ip, remote.port),
            transport: transport.label(),
        });
        while self.entries.len() > MAX_ENTRIES {
            if let Some(evicted) = self.entries.pop_back() {
                self.seen.remove(&evicted.key);
            }
        }
    }
}

/// `HH:MM:SS UTC+hh:mm` in the machine's local offset.
pub fn format_time_of_day(ts_unix_ms: i64) -> String {
    format_time_of_day_at(ts_unix_ms, LocalOffset::current())
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::{AppRef, HostSource, RemoteEndpoint, Transport};

    use super::*;

    fn event(app: &str, ts: i64) -> ActivityEvent {
        ActivityEvent::NewAppConnection {
            app: AppRef {
                app_identity_id: app.into(),
                display_name: format!("App {app}"),
                exe_path: None,
                pid: None,
                services: vec![],
                systemd_unit: None,
            },
            remote: RemoteEndpoint::new("10.0.0.1".parse().unwrap(), 443, None, HostSource::None),
            transport: Transport::Tcp,
            ts_unix_ms: ts,
        }
    }

    #[test]
    fn lists_newest_first_and_drops_duplicates() {
        let mut feed = NewAppFeed::default();
        feed.on_activity(&event("a", 1));
        feed.on_activity(&event("b", 2));
        feed.on_activity(&event("b", 2));
        let apps: Vec<&str> = feed.entries().map(|e| e.app.as_str()).collect();
        assert_eq!(apps, vec!["App b", "App a"]);
    }

    #[test]
    fn caps_the_list_and_forgets_evicted_keys() {
        let mut feed = NewAppFeed::default();
        for ts in 0..=MAX_ENTRIES as i64 {
            feed.on_activity(&event("a", ts));
        }
        assert_eq!(feed.entries().count(), MAX_ENTRIES);
        assert_eq!(feed.seen.len(), MAX_ENTRIES);
        feed.on_activity(&event("a", 0));
        assert_eq!(feed.entries().next().map(|e| e.ts_unix_ms), Some(0));
    }

    #[test]
    fn ignores_other_activity_and_clears_degraded_on_data() {
        let mut feed = NewAppFeed::default();
        feed.set_degraded(Some("fallback".into()));
        feed.on_activity(&ActivityEvent::BandwidthThresholdCrossed {
            app: match event("a", 1) {
                ActivityEvent::NewAppConnection { app, .. } => app,
                _ => unreachable!(),
            },
            direction: uplink_proto::network::Direction::Outbound,
            observed_bps: 1.0,
            threshold_bps: 1,
            above: true,
            ts_unix_ms: 1,
        });
        assert!(feed.is_empty());
        assert!(feed.degraded().is_some());
        feed.on_activity(&event("a", 1));
        assert!(feed.degraded().is_none());
    }

    #[test]
    fn formats_a_time_of_day() {
        assert_eq!(format_time_of_day(3_723_000), "01:02:03 UTC");
        assert_eq!(format_time_of_day(-1000), "23:59:59 UTC");
    }
}
