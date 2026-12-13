//! The "new app first seen" feed.

use std::collections::VecDeque;

use uplink_proto::events::{field, EventRecord, SourceRef};
use uplink_proto::network::ActivityEvent;
use uplink_proto::query::{TimeRange, MAX_EVENTS_LIMIT};

use super::lib::targets::{AppTarget, HostTarget};
use crate::format::time::{format_time_of_day_local, LocalOffset};
use crate::kit::chart::{ChartData, ChartKind, ChartState, Series, Tone as ChartTone};
use crate::kit::range_picker::TimeRangePreset;
use crate::kit::timeline::{bucket_items, bucket_size_for, BucketSize};
use crate::motion::MotionClock;

const MAX_ENTRIES: usize = MAX_EVENTS_LIMIT as usize;
/// Events requested from the log for the selected range.
pub const HISTORY_LIMIT: u32 = MAX_EVENTS_LIMIT;
/// Most rows the list renders; the chart brush, the filter or a shorter range narrows it.
pub const LIST_LIMIT: usize = 400;
pub const DEFAULT_PRESET: TimeRangePreset = TimeRangePreset::ThirtyDays;

const TITLE_PREFIXES: [&str; 2] = ["New network app: ", "New network service: "];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewApp {
    /// App identity id, or the event id for rows that predate structured fields.
    pub key: String,
    pub ts_unix_ms: i64,
    pub app: String,
    pub remote: String,
    pub transport: String,
    pub app_target: AppTarget,
    /// `None` for rows that predate the structured remote fields.
    pub host_target: Option<HostTarget>,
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
        let app = TITLE_PREFIXES
            .iter()
            .find_map(|prefix| record.title.strip_prefix(prefix))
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
        let host_target = value(field::REMOTE_IP)
            .and_then(|ip| ip.parse().ok())
            .map(|ip| HostTarget {
                ip,
                port: value(field::REMOTE_PORT).and_then(|port| port.parse().ok()),
                host: value(field::REMOTE_HOST).map(str::to_owned),
            });
        let app_target = AppTarget::from_event_fields(record, &app);
        Self {
            key,
            ts_unix_ms: record.ts_unix_ms,
            app,
            remote,
            transport,
            app_target,
            host_target,
        }
    }
}

/// First-seen apps inside the selected range, newest first, one entry per app.
#[derive(Debug)]
pub struct NewAppFeed {
    entries: VecDeque<NewApp>,
    /// Set while the fallback route cannot serve this feed, which needs the agent.
    degraded: Option<String>,
    /// Set when the event log does not record first-seen events.
    not_recorded: bool,
    /// Set when the last first-seen query failed.
    load_error: Option<String>,
    preset: TimeRangePreset,
    /// The window entries are kept for; its end grows with live arrivals.
    range: TimeRange,
    /// `(bucket start, apps first seen in it)`.
    buckets: Vec<(i64, u32)>,
    size: BucketSize,
    chart: ChartState,
    selection: Option<TimeRange>,
}

impl NewAppFeed {
    pub fn new(now_ms: i64) -> Self {
        let range = DEFAULT_PRESET.window_ending_at(now_ms);
        Self {
            entries: VecDeque::new(),
            degraded: None,
            not_recorded: false,
            load_error: None,
            preset: DEFAULT_PRESET,
            range,
            buckets: Vec::new(),
            size: bucket_size_for(range.start_unix_ms, range.end_unix_ms),
            chart: ChartState::new(ChartKind::StackedBar),
            selection: None,
        }
    }

    #[cfg(test)]
    pub fn entries(&self) -> impl Iterator<Item = &NewApp> {
        self.entries.iter()
    }

    /// The entry of the app with `key`, while it is in the feed.
    pub fn entry(&self, key: &str) -> Option<&NewApp> {
        self.entries.iter().find(|entry| entry.key == key)
    }

    /// Entries inside the brushed selection, or all of them without one.
    pub fn selected_entries(&self) -> impl Iterator<Item = &NewApp> {
        let selection = self.selection;
        self.entries
            .iter()
            .filter(move |e| selection.is_none_or(|s| s.contains(e.ts_unix_ms)))
    }

    pub fn preset(&self) -> TimeRangePreset {
        self.preset
    }

    pub fn selection(&self) -> Option<TimeRange> {
        self.selection
    }

    pub fn chart(&self) -> &ChartState {
        &self.chart
    }

    /// Chooses the range to load next; the brush no longer applies.
    pub fn select_preset(&mut self, preset: TimeRangePreset) {
        self.preset = preset;
        self.selection = None;
    }

    /// Slides the window to end at `now_ms`, drops entries that fell out of it and returns it for
    /// the log query.
    pub fn begin_load(&mut self, now_ms: i64) -> TimeRange {
        self.range = self.preset.window_ending_at(now_ms);
        let start = self.range.start_unix_ms;
        self.entries.retain(|e| e.ts_unix_ms >= start);
        self.range
    }

    /// Whether a loaded range belongs to the window currently wanted.
    pub fn expects(&self, range: TimeRange) -> bool {
        range.start_unix_ms == self.range.start_unix_ms
    }

    /// Applies a brushed range, snapped to bucket edges. Returns whether a selection resulted.
    pub fn brush(&mut self, brushed: TimeRange) -> bool {
        let inside: Vec<i64> = self
            .buckets
            .iter()
            .map(|b| b.0)
            .filter(|start| brushed.contains(*start))
            .collect();
        let (first, last) = match (inside.first(), inside.last()) {
            (Some(first), Some(last)) => (*first, *last),
            _ => {
                let middle = brushed.start_unix_ms + brushed.duration_ms() / 2;
                let Some(nearest) = self.buckets.iter().min_by_key(|b| (b.0 - middle).abs()) else {
                    self.selection = None;
                    return false;
                };
                (nearest.0, nearest.0)
            }
        };
        self.selection = Some(TimeRange::new(first, last + self.size.duration_ms()));
        true
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Entries inside the window, before any selection.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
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

    /// Why the last load failed; cleared by the next successful one.
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn set_load_error(&mut self, reason: String) {
        self.load_error = Some(reason);
    }

    /// Text for the empty list.
    pub fn empty_title(&self) -> &'static str {
        if self.load_error.is_some() {
            "New apps could not be loaded"
        } else if self.not_recorded {
            "First-seen events are turned off"
        } else {
            "No new apps in this range"
        }
    }

    pub fn empty_description(&self) -> Option<String> {
        if let Some(reason) = &self.load_error {
            return Some(reason.clone());
        }
        Some(if self.not_recorded {
            "Turn on Network first seen in Events > Types to list new apps here.".to_owned()
        } else {
            "Choose a longer time range.".to_owned()
        })
    }

    /// Merges loaded events with what the live feed already holds.
    pub fn on_history(&mut self, records: &[EventRecord], recorded: bool, clock: &MotionClock) {
        self.load_error = None;
        self.not_recorded = !recorded;
        for record in records {
            self.insert(NewApp::from_record(record));
        }
        self.rebuild(clock);
    }

    pub fn on_activity(&mut self, event: &ActivityEvent, clock: &MotionClock) {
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
            app_target: AppTarget::from_app_ref(app),
            host_target: Some(HostTarget::from_remote(remote)),
        });
        self.rebuild(clock);
    }

    /// Rebuilds the buckets and the chart from the entries.
    fn rebuild(&mut self, clock: &MotionClock) {
        if let Some(newest) = self.entries.front() {
            // The range end is exclusive.
            self.range.end_unix_ms = self.range.end_unix_ms.max(newest.ts_unix_ms + 1);
        }
        self.size = bucket_size_for(self.range.start_unix_ms, self.range.end_unix_ms);
        self.buckets = bucket_items(
            &self.entries,
            self.range.start_unix_ms,
            self.range.end_unix_ms,
            LocalOffset::current(),
            |e| e.ts_unix_ms,
            |start| (start, 0),
            |bucket, _| bucket.1 += 1,
        );
        if self
            .selection
            .is_some_and(|s| !self.buckets.iter().any(|b| s.contains(b.0)))
        {
            self.selection = None;
        }
        let xs = self.buckets.iter().map(|b| b.0).collect();
        let counts = self.buckets.iter().map(|b| Some(b.1 as f32)).collect();
        let data =
            ChartData::new(xs).with_series(Series::new("New apps", counts).tone(ChartTone::Info));
        // Pad half a bucket so the first and last bars are not clipped by the plot edge.
        let half = self.size.duration_ms() / 2;
        let window = match (self.buckets.first(), self.buckets.last()) {
            (Some(first), Some(last)) => Some(TimeRange::new(first.0 - half, last.0 + half)),
            _ => None,
        };
        self.chart.set_data(data, clock);
        self.chart.set_window(window, clock);
    }

    /// Keeps the first entry seen for an app, orders newest first and applies the cap.
    fn insert(&mut self, entry: NewApp) {
        if entry.ts_unix_ms < self.range.start_unix_ms
            || self.entries.iter().any(|e| e.key == entry.key)
        {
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

/// `HH:MM:SS CST` in the displayed zone.
pub fn format_time_of_day(ts_unix_ms: i64) -> String {
    format_time_of_day_local(ts_unix_ms)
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
                system_process: false,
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
    fn records_carry_their_action_targets() {
        let app = NewApp::from_record(&record(
            1,
            5,
            &[
                (field::EXE_PATH, "/usr/bin/curl"),
                (field::REMOTE_IP, "1.1.1.1"),
                (field::REMOTE_PORT, "443"),
            ],
        ));
        assert_eq!(app.app_target.exe_path.as_deref(), Some("/usr/bin/curl"));
        let host = app.host_target.unwrap();
        assert_eq!(
            (host.ip.to_string(), host.port),
            ("1.1.1.1".into(), Some(443))
        );
        assert!(NewApp::from_record(&record(1, 5, &[]))
            .host_target
            .is_none());
    }

    #[test]
    fn strips_the_service_title_prefix() {
        let mut service = record(1, 5, &[]);
        service.kind = EventKind::NetworkServiceFirstSeen;
        service.title = "New network service: Dnscache".into();
        assert_eq!(NewApp::from_record(&service).app, "Dnscache");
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

    const HOUR: i64 = 3_600_000;
    const NOW: i64 = 1_789_430_400_000 + 12 * HOUR;

    fn setup() -> (NewAppFeed, MotionClock) {
        let clock = MotionClock::new(std::time::Instant::now(), true);
        let mut feed = NewAppFeed::new(NOW);
        feed.select_preset(TimeRangePreset::OneDay);
        feed.begin_load(NOW);
        (feed, clock)
    }

    fn app_record(app: &str, ts: i64) -> EventRecord {
        record(ts, ts, &[(field::APP_ID, app)])
    }

    fn counts(feed: &NewAppFeed) -> Vec<u32> {
        feed.buckets.iter().map(|b| b.1).collect()
    }

    #[test]
    fn an_entry_is_found_by_key_until_it_leaves_the_range() {
        let (mut feed, clock) = setup();
        feed.on_activity(&event("a", NOW - 2 * HOUR), &clock);
        let opened = feed.entry("a").unwrap().app_target.clone();
        feed.on_activity(&event("b", NOW - 1), &clock);
        assert_eq!(feed.entry("a").unwrap().app_target, opened);
        assert_eq!(opened.display_name, "App a");
        assert!(feed.entry("missing").is_none());
        feed.select_preset(TimeRangePreset::OneHour);
        feed.begin_load(NOW);
        assert!(feed.entry("a").is_none());
    }

    #[test]
    fn lists_newest_first_and_drops_duplicates() {
        let (mut feed, clock) = setup();
        feed.on_activity(&event("a", NOW - 2), &clock);
        feed.on_activity(&event("b", NOW - 1), &clock);
        feed.on_activity(&event("b", NOW - 1), &clock);
        let apps: Vec<&str> = feed.entries().map(|e| e.app.as_str()).collect();
        assert_eq!(apps, vec!["App b", "App a"]);
    }

    #[test]
    fn history_merges_with_live_entries_by_app() {
        let (mut feed, clock) = setup();
        feed.on_activity(&event("curl", NOW - 30), &clock);
        feed.on_activity(&event("live", NOW - 10), &clock);
        feed.on_history(
            &[
                record(2, NOW - 20, &[(field::APP_ID, "old")]),
                record(1, NOW - 40, &[]),
            ],
            true,
            &clock,
        );
        let keys: Vec<&str> = feed.entries().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["live", "old", "curl"]);
        assert_eq!(feed.entries().last().map(|e| e.ts_unix_ms), Some(NOW - 30));
    }

    #[test]
    fn keeps_more_entries_than_the_old_cap() {
        let (mut feed, clock) = setup();
        let records: Vec<_> = (0..250)
            .map(|n| app_record(&format!("a{n}"), NOW - HOUR - n))
            .collect();
        feed.on_history(&records, true, &clock);
        assert_eq!(feed.len(), 250);
        const { assert!(HISTORY_LIMIT > 100) };
    }

    #[test]
    fn counts_first_seen_apps_per_bucket() {
        let (mut feed, clock) = setup();
        let first = NOW - 2 * HOUR + 10 * 60_000;
        feed.on_history(
            &[
                app_record("a", first),
                app_record("b", first + 60_000),
                app_record("c", NOW - 5 * HOUR + 10 * 60_000),
            ],
            true,
            &clock,
        );
        let counts = counts(&feed);
        assert_eq!(counts.iter().sum::<u32>(), 3);
        assert_eq!(counts.iter().copied().max(), Some(2));
        assert_eq!(feed.chart().data().xs.len(), counts.len());
    }

    #[test]
    fn a_brush_narrows_the_list_and_clearing_restores_it() {
        let (mut feed, clock) = setup();
        let early = NOW - 20 * HOUR;
        let late = NOW - 2 * HOUR;
        feed.on_history(
            &[app_record("a", early), app_record("b", late)],
            true,
            &clock,
        );
        assert_eq!(feed.selected_entries().count(), 2);

        assert!(feed.brush(TimeRange::new(late - HOUR / 2, late + HOUR)));
        let keys: Vec<&str> = feed.selected_entries().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["b"]);

        feed.clear_selection();
        assert_eq!(feed.selected_entries().count(), 2);
    }

    #[test]
    fn a_new_range_requests_its_window_and_drops_entries_outside_it() {
        let (mut feed, clock) = setup();
        feed.on_history(
            &[
                app_record("a", NOW - 20 * HOUR),
                app_record("b", NOW - HOUR),
            ],
            true,
            &clock,
        );
        feed.select_preset(TimeRangePreset::OneHour);
        let range = feed.begin_load(NOW);
        assert_eq!(range, TimeRange::new(NOW - HOUR, NOW));
        assert!(feed.expects(range));
        assert!(!feed.expects(TimeRange::new(NOW - 24 * HOUR, NOW)));
        let keys: Vec<&str> = feed.entries().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["b"]);
    }

    #[test]
    fn empty_state_reflects_the_recording_setting() {
        let (mut feed, clock) = setup();
        feed.on_history(&[], true, &clock);
        assert_eq!(feed.empty_title(), "No new apps in this range");
        assert!(!feed.empty_description().unwrap().contains("Events > Types"));
        feed.on_history(&[], false, &clock);
        assert!(feed.not_recorded);
        assert!(feed.empty_description().unwrap().contains("Events > Types"));
    }

    #[test]
    fn a_failed_load_keeps_live_entries_and_a_later_load_clears_it() {
        let (mut feed, clock) = setup();
        feed.on_activity(&event("live", NOW - 10), &clock);
        feed.set_load_error("query failed".into());
        assert_eq!(feed.len(), 1);
        assert_eq!(feed.empty_title(), "New apps could not be loaded");
        assert_eq!(feed.empty_description().as_deref(), Some("query failed"));
        feed.on_history(&[], true, &clock);
        assert!(feed.load_error().is_none());
        assert_eq!(feed.empty_title(), "No new apps in this range");
    }

    #[test]
    fn ignores_other_activity_and_clears_degraded_on_data() {
        let (mut feed, clock) = setup();
        feed.set_degraded(Some("fallback".into()));
        feed.on_activity(
            &ActivityEvent::BandwidthThresholdCrossed {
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
            },
            &clock,
        );
        assert!(feed.is_empty());
        assert!(feed.degraded().is_some());
        feed.on_activity(&event("a", NOW - 1), &clock);
        assert!(feed.degraded().is_none());
    }

    #[test]
    fn formats_a_time_of_day() {
        assert_eq!(format_time_of_day(3_723_000), "01:02:03 UTC");
        assert_eq!(format_time_of_day(-1000), "23:59:59 UTC");
    }
}
