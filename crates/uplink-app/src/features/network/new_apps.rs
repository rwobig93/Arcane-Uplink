//! The "new app first seen" feed.

use std::collections::VecDeque;

use uplink_proto::events::{field, EventRecord, SourceRef};
use uplink_proto::network::ActivityEvent;

use crate::format::time::{format_time_of_day_at, LocalOffset};

const MAX_ENTRIES: usize = 100;
/// Events requested from the log when the tab loads.
pub const HISTORY_LIMIT: u32 = 100;

const TITLE_PREFIX: &str = "New network app: ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewApp {
    /// App identity id, or the event id for rows that predate structured fields.
    pub key: String,
    pub ts_unix_ms: i64,
    pub app: String,
    pub remote: String,
    pub transport: String,
}

impl NewApp {
    /// Maps a first-seen event; rows without structured fields fall back to title and summary.
    pub fn from_record(record: &EventRecord) -> Self {
        let value = |key: &str| {
            record
                .fields
                .iter()
                .find(|f| f.key == key && !f.value.is_empty())
                .map(|f| f.value.as_str())
        };
        let key = value(field::APP_ID)
            .map(str::to_owned)
            .or_else(|| match &record.source_ref {
                Some(SourceRef::NetworkApp { app_identity_id }) => Some(app_identity_id.clone()),
                _ => None,
            })
            .unwrap_or_else(|| format!("event:{}", record.id));
        let app = record
            .title
            .strip_prefix(TITLE_PREFIX)
            .unwrap_or(&record.title)
            .to_owned();
        let remote = match (value(field::REMOTE_IP), value(field::REMOTE_PORT)) {
            (Some(ip), Some(port)) => {
                format!("{}:{port}", value(field::REMOTE_HOST).unwrap_or(ip))
            }
            _ => record
                .summary
                .rsplit_once(" to ")
                .map_or_else(|| record.summary.clone(), |(_, target)| target.to_owned()),
        };
        let transport = value(field::TRANSPORT)
            .map(str::to_owned)
            .or_else(|| {
                ["tcp", "udp"]
                    .into_iter()
                    .find(|t| record.summary.contains(&format!("first {t} connection")))
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        Self {
            key,
            ts_unix_ms: record.ts_unix_ms,
            app,
            remote,
            transport,
        }
    }
}

/// Newest first, capped, one entry per app.
#[derive(Debug, Default)]
pub struct NewAppFeed {
    entries: VecDeque<NewApp>,
    /// Set while the fallback route cannot serve this feed, which needs the agent.
    degraded: Option<String>,
    /// Set when the event log does not record first-seen events.
    not_recorded: bool,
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

    /// Text for the empty list.
    pub fn empty_title(&self) -> &'static str {
        if self.not_recorded {
            "First-seen events are turned off"
        } else {
            "No new apps since install"
        }
    }

    pub fn empty_description(&self) -> Option<&'static str> {
        self.not_recorded
            .then_some("Turn on Network first seen in Events > Types to list new apps here.")
    }

    /// Merges loaded events with what the live feed already holds.
    pub fn on_history(&mut self, records: &[EventRecord], recorded: bool) {
        self.not_recorded = !recorded;
        for record in records {
            self.insert(NewApp::from_record(record));
        }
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
        self.insert(NewApp {
            key: app.app_identity_id.clone(),
            ts_unix_ms: *ts_unix_ms,
            app: app.display_name.clone(),
            remote: format!("{}:{}", remote.ip, remote.port),
            transport: transport.label().to_owned(),
        });
    }

    /// Keeps the first entry seen for an app, orders newest first and applies the cap.
    fn insert(&mut self, entry: NewApp) {
        if self.entries.iter().any(|e| e.key == entry.key) {
            return;
        }
        let at = self
            .entries
            .iter()
            .position(|e| e.ts_unix_ms < entry.ts_unix_ms)
            .unwrap_or(self.entries.len());
        self.entries.insert(at, entry);
        self.entries.truncate(MAX_ENTRIES);
    }
}

/// `HH:MM:SS UTC+hh:mm` in the machine's local offset.
pub fn format_time_of_day(ts_unix_ms: i64) -> String {
    format_time_of_day_at(ts_unix_ms, LocalOffset::offset_at(ts_unix_ms))
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::{Criticality, EventField, EventKind};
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

    fn record(id: i64, ts: i64, fields: &[(&str, &str)]) -> EventRecord {
        EventRecord {
            id,
            ts_unix_ms: ts,
            kind: EventKind::NetworkFirstSeen,
            criticality: Criticality::Log,
            title: "New network app: Curl".into(),
            summary: "Curl made its first tcp connection, to example.test:443".into(),
            details: None,
            source_ref: Some(SourceRef::NetworkApp {
                app_identity_id: "curl".into(),
            }),
            dedup_key: None,
            read: true,
            fields: fields
                .iter()
                .map(|(k, v)| EventField::new(*k, *v))
                .collect(),
            path: None,
        }
    }

    #[test]
    fn maps_a_record_with_structured_fields() {
        let app = NewApp::from_record(&record(
            1,
            5,
            &[
                (field::APP_ID, "app-9"),
                (field::REMOTE_IP, "10.0.0.1"),
                (field::REMOTE_PORT, "443"),
                (field::REMOTE_HOST, "example.test"),
                (field::TRANSPORT, "udp"),
            ],
        ));
        assert_eq!(app.key, "app-9");
        assert_eq!(app.app, "Curl");
        assert_eq!(app.remote, "example.test:443");
        assert_eq!(app.transport, "udp");
        assert_eq!(app.ts_unix_ms, 5);
    }

    #[test]
    fn maps_a_legacy_record_from_title_and_summary() {
        let app = NewApp::from_record(&record(1, 5, &[]));
        assert_eq!(app.key, "curl");
        assert_eq!(app.app, "Curl");
        assert_eq!(app.remote, "example.test:443");
        assert_eq!(app.transport, "tcp");
        let mut orphan = record(7, 5, &[]);
        orphan.source_ref = None;
        assert_eq!(NewApp::from_record(&orphan).key, "event:7");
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
    fn history_merges_with_live_entries_by_app() {
        let mut feed = NewAppFeed::default();
        feed.on_activity(&event("curl", 10));
        feed.on_activity(&event("live", 30));
        feed.on_history(
            &[record(2, 20, &[(field::APP_ID, "old")]), record(1, 5, &[])],
            true,
        );
        let keys: Vec<&str> = feed.entries().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["live", "old", "curl"]);
        assert_eq!(feed.entries().last().map(|e| e.ts_unix_ms), Some(10));
    }

    #[test]
    fn caps_the_list_dropping_the_oldest() {
        let mut feed = NewAppFeed::default();
        for n in 0..=MAX_ENTRIES as i64 {
            feed.on_activity(&event(&format!("a{n}"), n));
        }
        assert_eq!(feed.entries().count(), MAX_ENTRIES);
        assert_eq!(feed.entries().last().map(|e| e.ts_unix_ms), Some(1));
    }

    #[test]
    fn empty_state_reflects_the_recording_setting() {
        let mut feed = NewAppFeed::default();
        feed.on_history(&[], true);
        assert_eq!(feed.empty_title(), "No new apps since install");
        assert!(feed.empty_description().is_none());
        feed.on_history(&[], false);
        assert!(feed.not_recorded);
        assert!(feed.empty_description().unwrap().contains("Events > Types"));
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
            source: Default::default(),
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
