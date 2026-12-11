//! Pure filter, grouping and list-state helpers for the event log.

use std::collections::BTreeSet;

use uplink_proto::events::{
    Criticality, EventKind, EventListQuery, EventRecord, HardwareClass, SourceRef,
};
use uplink_proto::query::TimeRange;

use crate::features::Route;
use crate::kit::icon::Icon;

/// Rows requested per page.
pub const PAGE_SIZE: u32 = 200;

/// Filter chip: a set of related kinds shown as one choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KindGroup {
    Network,
    Installs,
    Updates,
    SystemFiles,
    Devices,
    Reachability,
}

impl KindGroup {
    pub const ALL: [KindGroup; 6] = [
        KindGroup::Network,
        KindGroup::Installs,
        KindGroup::Updates,
        KindGroup::SystemFiles,
        KindGroup::Devices,
        KindGroup::Reachability,
    ];

    pub fn label(self) -> &'static str {
        match self {
            KindGroup::Network => "Network",
            KindGroup::Installs => "Installs",
            KindGroup::Updates => "Arcane Uplink",
            KindGroup::SystemFiles => "System files",
            KindGroup::Devices => "Devices and hardware",
            KindGroup::Reachability => "Reachability",
        }
    }

    /// The group a kind belongs to; kinds from a newer agent have none.
    pub fn of(kind: &EventKind) -> Option<KindGroup> {
        Some(match kind {
            EventKind::NetworkFirstSeen
            | EventKind::NetworkServiceFirstSeen
            | EventKind::NetworkThroughput => KindGroup::Network,
            EventKind::InstallAdded
            | EventKind::InstallUpdated
            | EventKind::InstallRemoved
            | EventKind::InstallFailed => KindGroup::Installs,
            EventKind::AgentUpdateAvailable
            | EventKind::AgentVersionChanged
            | EventKind::AgentServiceChanged => KindGroup::Updates,
            EventKind::SystemFileChanged => KindGroup::SystemFiles,
            EventKind::DeviceAdded | EventKind::DeviceRemoved | EventKind::HardwareChanged(_) => {
                KindGroup::Devices
            }
            EventKind::ReachabilityIncident => KindGroup::Reachability,
            EventKind::Other(_) => return None,
        })
    }

    pub fn kinds(self) -> Vec<EventKind> {
        EventKind::known()
            .into_iter()
            .filter(|kind| KindGroup::of(kind) == Some(self))
            .collect()
    }
}

/// Icon shown beside an event of this kind.
pub fn kind_icon(kind: &EventKind) -> Icon {
    match kind {
        EventKind::NetworkFirstSeen
        | EventKind::NetworkServiceFirstSeen
        | EventKind::NetworkThroughput => Icon::Network,
        EventKind::InstallAdded
        | EventKind::InstallUpdated
        | EventKind::InstallRemoved
        | EventKind::InstallFailed => Icon::Package,
        EventKind::AgentUpdateAvailable | EventKind::AgentVersionChanged => Icon::CloudDownload,
        EventKind::AgentServiceChanged => Icon::Info,
        EventKind::SystemFileChanged => Icon::FileText,
        EventKind::DeviceAdded | EventKind::DeviceRemoved => Icon::Usb,
        EventKind::HardwareChanged(HardwareClass::Gpu) => Icon::MonitorCog,
        EventKind::HardwareChanged(_) => Icon::Microchip,
        EventKind::ReachabilityIncident => Icon::Radar,
        EventKind::Other(_) => Icon::CircleHelp,
    }
}

/// Where "Go to ..." leads; devices have no screen of their own.
pub fn route_for(source: &SourceRef) -> Option<Route> {
    match source {
        SourceRef::InstallPackage { .. } => Some(Route::Installs),
        SourceRef::NetworkApp { .. } => Some(Route::Network),
        SourceRef::ReachabilityTarget { .. } => Some(Route::Reachability),
        SourceRef::Alert { .. } => Some(Route::Alerts),
        SourceRef::Device { .. } => None,
    }
}

/// Whether the calling user still has to read `record`.
pub fn is_unread(record: &EventRecord) -> bool {
    !record.read && record.criticality.tracks_read_state()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventFilter {
    pub groups: BTreeSet<KindGroup>,
    pub min_criticality: Option<Criticality>,
    pub unread_only: bool,
    pub search: String,
}

impl EventFilter {
    pub fn is_active(&self) -> bool {
        *self != Self::default()
    }

    pub fn toggle_group(&mut self, group: KindGroup) {
        if !self.groups.remove(&group) {
            self.groups.insert(group);
        }
    }

    pub fn matches(&self, record: &EventRecord) -> bool {
        self.matches_needle(record, &self.needle())
    }

    /// The lowercased search text; compute it once per pass over many records.
    pub fn needle(&self) -> String {
        self.search.trim().to_lowercase()
    }

    pub fn matches_needle(&self, record: &EventRecord, needle: &str) -> bool {
        if !self.groups.is_empty()
            && !KindGroup::of(&record.kind).is_some_and(|group| self.groups.contains(&group))
        {
            return false;
        }
        if self
            .min_criticality
            .is_some_and(|min| record.criticality < min)
        {
            return false;
        }
        if self.unread_only && !is_unread(record) {
            return false;
        }
        Self::matches_search(record, needle)
    }

    fn matches_search(record: &EventRecord, needle: &str) -> bool {
        if needle.is_empty() {
            return true;
        }
        [
            Some(record.title.as_str()),
            Some(record.summary.as_str()),
            record.details.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|field| field.to_lowercase().contains(needle))
            || record.kind.id().contains(needle)
    }

    /// The server-side part of the filter (everything but the text search).
    pub fn query(&self, range: TimeRange, before_id: Option<i64>) -> EventListQuery {
        let mut query = EventListQuery::new(range, PAGE_SIZE);
        query.kinds = self.groups.iter().flat_map(|group| group.kinds()).collect();
        query.min_criticality = self.min_criticality;
        query.unread_only = self.unread_only;
        query.before_id = before_id;
        query
    }
}

/// Loaded rows, newest first, and the current user's unread count.
#[derive(Debug, Clone, Default)]
pub struct EventLog {
    records: Vec<EventRecord>,
    unread: u32,
    /// Bumped whenever the rows change, so derived views know when to rebuild.
    revision: u64,
}

impl EventLog {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn records(&self) -> &[EventRecord] {
        &self.records
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn unread(&self) -> u32 {
        self.unread
    }

    pub fn set_unread(&mut self, unread: u32) {
        self.unread = unread;
    }

    pub fn newest_id(&self) -> Option<i64> {
        self.records.first().map(|record| record.id)
    }

    pub fn oldest_id(&self) -> Option<i64> {
        self.records.last().map(|record| record.id)
    }

    pub fn get(&self, id: i64) -> Option<&EventRecord> {
        self.records.iter().find(|record| record.id == id)
    }

    /// Replaces every row with a freshly loaded page.
    pub fn replace(&mut self, mut records: Vec<EventRecord>) {
        records.sort_by_key(|record| std::cmp::Reverse(record.id));
        records.dedup_by_key(|record| record.id);
        self.records = records;
        self.revision += 1;
    }

    /// Appends an older page; returns how many rows were new.
    pub fn extend_older(&mut self, page: Vec<EventRecord>) -> usize {
        self.revision += 1;
        let before = self.records.len();
        for record in page {
            if self.records.iter().all(|known| known.id != record.id) {
                self.records.push(record);
            }
        }
        self.records
            .sort_by_key(|record| std::cmp::Reverse(record.id));
        self.records.len() - before
    }

    /// Inserts a streamed row; an unread one raises the unread count. Returns
    /// `false` for a row already loaded.
    pub fn prepend(&mut self, record: EventRecord) -> bool {
        if self.records.iter().any(|known| known.id == record.id) {
            return false;
        }
        if is_unread(&record) {
            self.unread = self.unread.saturating_add(1);
        }
        let at = self.records.partition_point(|known| known.id > record.id);
        self.records.insert(at, record);
        self.revision += 1;
        true
    }

    /// Marks one row read; returns whether it changed.
    pub fn mark_read(&mut self, id: i64) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        if !is_unread(record) {
            return false;
        }
        record.read = true;
        self.unread = self.unread.saturating_sub(1);
        self.revision += 1;
        true
    }

    /// Marks one row unread; returns whether it changed. Rows that never track read state
    /// and rows already unread are left alone.
    pub fn mark_unread(&mut self, id: i64) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        if !record.criticality.tracks_read_state() || !record.read {
            return false;
        }
        record.read = false;
        self.unread = self.unread.saturating_add(1);
        self.revision += 1;
        true
    }

    /// The watermark "Mark all as read" sends: the newest id on screen, so
    /// rows that arrive afterwards stay unread. `None` when nothing is unread.
    pub fn mark_all_target(&self) -> Option<i64> {
        if self.unread == 0 {
            return None;
        }
        self.newest_id()
    }

    /// Marks every loaded row with `id <= up_to_id` read.
    pub fn mark_all_read(&mut self, up_to_id: i64) {
        self.revision += 1;
        for record in self
            .records
            .iter_mut()
            .filter(|record| record.id <= up_to_id)
        {
            record.read = true;
        }
        self.unread = self.records.iter().filter(|r| is_unread(r)).count() as u32;
    }

    /// Positions of the rows passing `filter`; `keep` stays listed even if it no longer
    /// matches, so a row does not vanish under the cursor when it is read.
    fn visible_indices(&self, filter: &EventFilter, keep: Option<i64>) -> Vec<usize> {
        let needle = filter.needle();
        self.records
            .iter()
            .enumerate()
            .filter(|(_, record)| Some(record.id) == keep || filter.matches_needle(record, &needle))
            .map(|(index, _)| index)
            .collect()
    }
}

/// The filtered rows of an [`EventLog`], rebuilt only when the log, the filter or the pinned
/// row changes so a redraw does not re-run the filter over every record.
#[derive(Debug, Default)]
pub struct VisibleRows {
    indices: Vec<usize>,
    revision: Option<u64>,
    filter: EventFilter,
    keep: Option<i64>,
}

impl VisibleRows {
    pub fn refresh(&mut self, log: &EventLog, filter: &EventFilter, keep: Option<i64>) {
        if self.revision == Some(log.revision) && self.keep == keep && self.filter == *filter {
            return;
        }
        self.indices = log.visible_indices(filter, keep);
        self.revision = Some(log.revision);
        self.keep = keep;
        self.filter = filter.clone();
    }

    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// The rows in list order.
    pub fn rows<'a>(&'a self, log: &'a EventLog) -> impl Iterator<Item = &'a EventRecord> {
        self.indices
            .iter()
            .filter_map(|&index| log.records.get(index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: i64, kind: EventKind, criticality: Criticality, read: bool) -> EventRecord {
        EventRecord {
            id,
            ts_unix_ms: 1_700_000_000_000 + id,
            kind,
            criticality,
            title: format!("Title {id}"),
            summary: format!("Summary {id}"),
            details: None,
            source_ref: None,
            dedup_key: None,
            read,
            fields: Vec::new(),
            path: None,
        }
    }

    fn sample() -> EventLog {
        let mut log = EventLog::default();
        log.replace(vec![
            record(1, EventKind::InstallAdded, Criticality::Event, true),
            record(2, EventKind::NetworkFirstSeen, Criticality::Event, false),
            record(3, EventKind::SystemFileChanged, Criticality::Log, true),
            record(4, EventKind::DeviceAdded, Criticality::Alert, false),
            record(
                5,
                EventKind::Other("future".into()),
                Criticality::Event,
                false,
            ),
        ]);
        log.set_unread(3);
        log
    }

    fn ids(log: &EventLog, filter: &EventFilter, keep: Option<i64>) -> Vec<i64> {
        let mut rows = VisibleRows::default();
        rows.refresh(log, filter, keep);
        rows.rows(log).map(|record| record.id).collect()
    }

    #[test]
    fn filters_combine() {
        let log = sample();
        assert_eq!(ids(&log, &EventFilter::default(), None), [5, 4, 3, 2, 1]);

        let mut filter = EventFilter::default();
        filter.toggle_group(KindGroup::Network);
        filter.toggle_group(KindGroup::Devices);
        assert_eq!(ids(&log, &filter, None), [4, 2]);

        filter.min_criticality = Some(Criticality::Alert);
        assert_eq!(ids(&log, &filter, None), [4]);

        filter.min_criticality = None;
        filter.unread_only = true;
        filter.search = "TITLE 2".into();
        assert_eq!(ids(&log, &filter, None), [2]);

        filter.search = "network_first".into();
        assert_eq!(ids(&log, &filter, None), [2]);
    }

    #[test]
    fn unknown_kinds_only_show_without_a_group_filter() {
        let log = sample();
        let mut filter = EventFilter::default();
        assert!(ids(&log, &filter, None).contains(&5));
        filter.toggle_group(KindGroup::Installs);
        assert!(!ids(&log, &filter, None).contains(&5));
    }

    #[test]
    fn log_rows_are_never_unread() {
        let filter = EventFilter {
            unread_only: true,
            ..Default::default()
        };
        let log = sample();
        assert_eq!(ids(&log, &filter, None), [5, 4, 2]);
        assert_eq!(ids(&log, &filter, Some(3)), [5, 4, 3, 2]);
    }

    #[test]
    fn filter_groups_match_the_types_tab() {
        let labels: Vec<_> = KindGroup::ALL.into_iter().map(KindGroup::label).collect();
        assert_eq!(
            labels,
            [
                "Network",
                "Installs",
                "Arcane Uplink",
                "System files",
                "Devices and hardware",
                "Reachability",
            ]
        );
    }

    #[test]
    fn server_query_carries_the_filter() {
        let mut filter = EventFilter::default();
        filter.toggle_group(KindGroup::Devices);
        filter.min_criticality = Some(Criticality::Event);
        filter.unread_only = true;
        let query = filter.query(TimeRange::new(0, 10), Some(9));
        assert_eq!(query.kinds.len(), HardwareClass::ALL.len() + 2);
        assert_eq!(query.min_criticality, Some(Criticality::Event));
        assert!(query.unread_only);
        assert_eq!(query.before_id, Some(9));
        assert_eq!(query.limit, PAGE_SIZE);
        assert!(EventFilter::default()
            .query(TimeRange::new(0, 1), None)
            .kinds
            .is_empty());
    }

    #[test]
    fn every_known_kind_has_a_group() {
        for kind in EventKind::known() {
            assert!(KindGroup::of(&kind).is_some(), "{kind}");
        }
    }

    #[test]
    fn mark_all_read_uses_the_newest_loaded_id() {
        let mut log = sample();
        assert_eq!(log.mark_all_target(), Some(5));
        log.mark_all_read(5);
        assert_eq!(log.unread(), 0);
        assert!(log.records().iter().all(|record| record.read));
        assert_eq!(log.mark_all_target(), None);
    }

    #[test]
    fn mark_all_read_leaves_rows_above_the_watermark_unread() {
        let mut log = sample();
        log.mark_all_read(3);
        assert_eq!(log.unread(), 2);
        assert_eq!(log.mark_all_target(), Some(5));
    }

    #[test]
    fn streamed_event_prepends_and_raises_unread() {
        let mut log = sample();
        let before = log.unread();
        assert!(log.prepend(record(
            6,
            EventKind::InstallFailed,
            Criticality::Event,
            false
        )));
        assert_eq!(log.newest_id(), Some(6));
        assert_eq!(log.unread(), before + 1);

        assert!(log.prepend(record(
            7,
            EventKind::SystemFileChanged,
            Criticality::Log,
            true
        )));
        assert_eq!(log.unread(), before + 1);
        assert!(!log.prepend(record(
            7,
            EventKind::SystemFileChanged,
            Criticality::Log,
            true
        )));
    }

    #[test]
    fn marking_a_row_read_lowers_unread_once() {
        let mut log = sample();
        assert!(log.mark_read(2));
        assert_eq!(log.unread(), 2);
        assert!(!log.mark_read(2));
        assert!(!log.mark_read(3));
        assert!(!log.mark_read(99));
        assert_eq!(log.unread(), 2);
    }

    #[test]
    fn marking_a_row_unread_raises_unread_once() {
        let mut log = sample();
        let revision = log.revision();
        assert!(log.mark_unread(1));
        assert!(!log.get(1).unwrap().read);
        assert_eq!(log.unread(), 4);
        assert!(log.revision() > revision);
        assert!(!log.mark_unread(1));
        assert!(!log.mark_unread(2));
        assert!(!log.mark_unread(99));
        assert_eq!(log.unread(), 4);
    }

    #[test]
    fn a_log_row_never_becomes_unread() {
        let mut log = sample();
        let revision = log.revision();
        assert!(!log.mark_unread(3));
        assert!(log.get(3).unwrap().read);
        assert_eq!(log.unread(), 3);
        assert_eq!(log.revision(), revision);
    }

    #[test]
    fn older_pages_append_without_duplicates() {
        let mut log = sample();
        let added = log.extend_older(vec![
            record(1, EventKind::InstallAdded, Criticality::Event, true),
            record(0, EventKind::InstallAdded, Criticality::Event, true),
        ]);
        assert_eq!(added, 1);
        assert_eq!(log.oldest_id(), Some(0));
    }

    #[test]
    fn source_refs_map_to_routes() {
        assert_eq!(
            route_for(&SourceRef::InstallPackage { key: "k".into() }),
            Some(Route::Installs)
        );
        assert_eq!(
            route_for(&SourceRef::NetworkApp {
                app_identity_id: "a".into()
            }),
            Some(Route::Network)
        );
        assert_eq!(
            route_for(&SourceRef::ReachabilityTarget {
                target_id: "t".into()
            }),
            Some(Route::Reachability)
        );
        assert_eq!(
            route_for(&SourceRef::Alert { alert_id: 1 }),
            Some(Route::Alerts)
        );
        assert_eq!(
            route_for(&SourceRef::Device {
                device_id: "d".into()
            }),
            None
        );
    }
}
