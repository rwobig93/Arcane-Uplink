//! Pure filter, grouping and list-state helpers for the event log.

use std::collections::BTreeSet;

use uplink_proto::events::{
    field, Criticality, EventKind, EventListQuery, EventRecord, HardwareClass, SourceRef,
};
use uplink_proto::host_changes::DeviceClass;
use uplink_proto::query::TimeRange;
use uplink_proto::reachability::ReachabilityEventKind;

use crate::features::network::HistoryScope;
use crate::features::reachability::IncidentLink;
use crate::features::Route;
use crate::kit::icon::Icon;
use crate::shell::ctx::AppCtx;
use crate::shell::destination::Destination;
use crate::shell::routing;
use crate::shell::scope::RouteScope;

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
            | EventKind::AgentServiceChanged
            | EventKind::EntityAction => KindGroup::Updates,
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
        EventKind::AgentServiceChanged | EventKind::EntityAction => Icon::Info,
        EventKind::SystemFileChanged => Icon::FileText,
        EventKind::DeviceAdded | EventKind::DeviceRemoved => Icon::Usb,
        EventKind::HardwareChanged(HardwareClass::Gpu) => Icon::MonitorCog,
        EventKind::HardwareChanged(_) => Icon::Microchip,
        EventKind::ReachabilityIncident => Icon::Radar,
        EventKind::Other(_) => Icon::CircleHelp,
    }
}

/// Where "Go to ..." leads: the screen of the event's own entity, narrowed to it where the
/// screen supports a scope.
#[derive(Debug, Clone, PartialEq)]
pub enum GoToTarget {
    /// Software timeline narrowed to one package around the event time.
    Software {
        key: String,
        at_unix_ms: i64,
        name: String,
    },
    /// Network history narrowed to one app or service.
    NetworkHistory(HistoryScope),
    /// The reachability incident dialog.
    Incident(IncidentLink),
    /// A screen, optionally on one of its tabs.
    Page(Destination),
}

/// Titles that put the entity name after a fixed prefix.
const INSTALL_TITLE_PREFIXES: [&str; 4] =
    ["Installed: ", "Updated: ", "Removed: ", "Install failed: "];
const NETWORK_TITLE_PREFIXES: [&str; 2] = ["New network app: ", "New network service: "];

/// Where each hardware class leads; `None` has no screen. A tab the build does not offer (for
/// example Storage before it ships) resolves to its screen without a tab.
const HARDWARE_DESTINATIONS: [(HardwareClass, Option<(Route, &str)>); 5] = [
    (HardwareClass::Disk, Some((Route::Resources, "storage"))),
    (HardwareClass::Gpu, Some((Route::Resources, "overview"))),
    (HardwareClass::Ram, Some((Route::Resources, "overview"))),
    (HardwareClass::Nic, Some((Route::Network, "live"))),
    (HardwareClass::Monitor, None),
];

impl GoToTarget {
    /// The target of `record`; `None` when the event has no screen of its own. Every kind is
    /// listed, so a new kind has to decide.
    pub fn for_record(record: &EventRecord) -> Option<Self> {
        if matches!(record.source_ref, Some(SourceRef::Alert { .. })) {
            return Some(Self::Page(Destination::route(Route::Alerts)));
        }
        match &record.kind {
            EventKind::NetworkFirstSeen
            | EventKind::NetworkServiceFirstSeen
            | EventKind::NetworkThroughput => Self::network(record),
            EventKind::InstallAdded
            | EventKind::InstallUpdated
            | EventKind::InstallRemoved
            | EventKind::InstallFailed => Self::software(record),
            EventKind::ReachabilityIncident => Self::incident(record),
            EventKind::AgentUpdateAvailable => Some(Self::Page(Destination::with_tab(
                Route::Settings,
                "updates",
            ))),
            EventKind::AgentServiceChanged => Some(Self::Page(Destination::with_tab(
                Route::Settings,
                "service",
            ))),
            EventKind::AgentVersionChanged => Some(Self::Page(Destination::route(Route::About))),
            EventKind::DeviceAdded | EventKind::DeviceRemoved => {
                Self::device_class(record).and_then(Self::hardware)
            }
            EventKind::HardwareChanged(class) => Self::hardware(*class),
            EventKind::SystemFileChanged | EventKind::EntityAction | EventKind::Other(_) => None,
        }
    }

    /// The button text; it names the destination.
    pub fn label(&self) -> String {
        match self {
            Self::Software { .. } => "Go to Software timeline".to_owned(),
            Self::NetworkHistory(_) => "Go to Network history".to_owned(),
            Self::Incident(_) => "Go to incident".to_owned(),
            Self::Page(destination) => match (destination.route, destination.tab) {
                (Route::Resources, Some("storage")) => "Go to Storage".to_owned(),
                (Route::Settings, Some("updates")) => "Go to Updates".to_owned(),
                (Route::Settings, Some("service")) => "Go to Service settings".to_owned(),
                (route, _) => format!("Go to {}", routing::label(route)),
            },
        }
    }

    /// Asks the shell to open the destination.
    pub fn go(self, ctx: &mut AppCtx) {
        match self {
            Self::Software {
                key, at_unix_ms, ..
            } => ctx.navigate_scoped(
                Route::Installs,
                RouteScope::InstallsPackage {
                    key,
                    at_unix_ms: Some(at_unix_ms),
                },
            ),
            Self::NetworkHistory(scope) => {
                ctx.navigate_scoped(Route::Network, RouteScope::NetworkHistory(scope));
            }
            Self::Incident(link) => {
                ctx.navigate_scoped(Route::Reachability, RouteScope::ReachabilityIncident(link));
            }
            Self::Page(destination) => ctx.navigate_destination(destination),
        }
    }

    /// The first non-empty value of the field `key`.
    fn value<'a>(record: &'a EventRecord, key: &str) -> Option<&'a str> {
        record
            .fields
            .iter()
            .find(|entry| entry.key == key && !entry.value.trim().is_empty())
            .map(|entry| entry.value.trim())
    }

    /// The part of the title after one of `prefixes`; events stored before they carried a
    /// name field only have the title.
    fn title_name<'a>(record: &'a EventRecord, prefixes: &[&str]) -> Option<&'a str> {
        prefixes
            .iter()
            .find_map(|prefix| record.title.strip_prefix(prefix))
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }

    fn software(record: &EventRecord) -> Option<Self> {
        let Some(SourceRef::InstallPackage { key }) = &record.source_ref else {
            return None;
        };
        let name = Self::value(record, field::PACKAGE_NAME)
            .or_else(|| Self::title_name(record, &INSTALL_TITLE_PREFIXES))
            .unwrap_or(key);
        Some(Self::Software {
            key: key.clone(),
            at_unix_ms: record.ts_unix_ms,
            name: name.to_owned(),
        })
    }

    fn network(record: &EventRecord) -> Option<Self> {
        let id = match &record.source_ref {
            Some(SourceRef::NetworkApp { app_identity_id }) => Some(app_identity_id.as_str()),
            _ => Self::value(record, field::APP_ID),
        }?;
        let exe_name = || {
            Self::value(record, field::EXE_PATH)
                .and_then(|path| path.rsplit(['\\', '/']).next())
                .filter(|name| !name.is_empty())
        };
        let name = Self::value(record, field::APP_NAME)
            .or_else(|| Self::title_name(record, &NETWORK_TITLE_PREFIXES))
            .or_else(exe_name)
            .unwrap_or(id);
        Some(Self::NetworkHistory(HistoryScope {
            app_identity_id: id.to_owned(),
            display_name: name.to_owned(),
        }))
    }

    /// An incident opens by its start: the stored time is the down event's own time, and
    /// repeats for the same target inside the dedup window are dropped.
    fn incident(record: &EventRecord) -> Option<Self> {
        let target_id = match &record.source_ref {
            Some(SourceRef::ReachabilityTarget { target_id }) => target_id.as_str(),
            _ => Self::value(record, field::TARGET)?,
        };
        Some(Self::Incident(IncidentLink {
            kind: ReachabilityEventKind::EndpointDown,
            target_id: target_id.to_owned(),
            ts_unix_ms: record.ts_unix_ms,
        }))
    }

    /// The hardware class a device event stored; plug-in devices have none.
    fn device_class(record: &EventRecord) -> Option<HardwareClass> {
        DeviceClass::from_id(Self::value(record, field::DEVICE_CLASS)?)?.hardware()
    }

    fn hardware(class: HardwareClass) -> Option<Self> {
        let (_, target) = HARDWARE_DESTINATIONS
            .iter()
            .find(|(known, _)| *known == class)?;
        let (route, tab) = (*target)?;
        Some(Self::Page(Destination::with_tab(route, tab)))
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

/// Sort key that lists the newest row first; the id breaks ties between equal times.
pub fn newest_first_key(record: &EventRecord) -> (std::cmp::Reverse<i64>, std::cmp::Reverse<i64>) {
    (
        std::cmp::Reverse(record.ts_unix_ms),
        std::cmp::Reverse(record.id),
    )
}

/// Whether `known` is the streamed, not yet stored copy of the stored row `stored`.
pub fn is_unstored_twin(known: &EventRecord, stored: &EventRecord) -> bool {
    known.id < 0
        && stored.id >= 0
        && known.ts_unix_ms == stored.ts_unix_ms
        && known.kind == stored.kind
        && known.title == stored.title
}

/// Loaded rows, newest first, and the current user's unread count.
#[derive(Debug, Clone, Default)]
pub struct EventLog {
    records: Vec<EventRecord>,
    unread: u32,
    /// Bumped whenever the rows change, so derived views know when to rebuild.
    revision: u64,
    /// The highest stored id seen on any page or stream; the agent's read watermark is an id,
    /// not a time, so it must cover rows that sort lower than the newest one shown.
    max_seen_stored_id: Option<i64>,
    /// Stored ids that replaced a row already read locally and still need the agent told.
    pending_read_sync: Vec<i64>,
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

    /// The oldest stored id, which paging continues from; streamed rows that are not stored
    /// yet carry negative ids and are skipped.
    pub fn oldest_id(&self) -> Option<i64> {
        self.records
            .iter()
            .map(|record| record.id)
            .filter(|id| *id >= 0)
            .min()
    }

    pub fn get(&self, id: i64) -> Option<&EventRecord> {
        self.records.iter().find(|record| record.id == id)
    }

    /// Replaces every row with a freshly loaded page.
    pub fn replace(&mut self, mut records: Vec<EventRecord>) {
        records.sort_by_key(newest_first_key);
        records.dedup_by_key(|record| record.id);
        self.max_seen_stored_id = None;
        self.note_stored_ids(&records);
        self.records = records;
        self.revision += 1;
    }

    fn note_stored_ids(&mut self, records: &[EventRecord]) {
        let page_max = records
            .iter()
            .map(|record| record.id)
            .filter(|id| *id >= 0)
            .max();
        self.max_seen_stored_id = self.max_seen_stored_id.max(page_max);
    }

    /// Stored ids whose read state the agent still has to be told about, drained.
    pub fn take_pending_read_sync(&mut self) -> Vec<i64> {
        std::mem::take(&mut self.pending_read_sync)
    }

    /// Appends an older page; returns how many rows were new.
    pub fn extend_older(&mut self, page: Vec<EventRecord>) -> usize {
        self.revision += 1;
        self.note_stored_ids(&page);
        let before = self.records.len();
        for record in page {
            if self.records.iter().all(|known| known.id != record.id) {
                self.records.push(record);
            }
        }
        self.records.sort_by_key(newest_first_key);
        self.records.len() - before
    }

    /// Inserts a streamed row; an unread one raises the unread count. Returns
    /// `false` for a row already loaded.
    pub fn prepend(&mut self, mut record: EventRecord) -> bool {
        if self.records.iter().any(|known| known.id == record.id) {
            return false;
        }
        if record.id >= 0 {
            self.max_seen_stored_id = self.max_seen_stored_id.max(Some(record.id));
        }
        if self.drop_unstored_twins(&record) && is_unread(&record) {
            record.read = true;
            self.pending_read_sync.push(record.id);
        }
        if is_unread(&record) {
            self.unread = self.unread.saturating_add(1);
        }
        let key = newest_first_key(&record);
        let at = self
            .records
            .partition_point(|known| newest_first_key(known) < key);
        self.records.insert(at, record);
        self.revision += 1;
        true
    }

    /// Removes the streamed, not yet stored copy of `stored`, so its stored announce does not
    /// leave a duplicate. Returns whether a removed copy had been read locally.
    fn drop_unstored_twins(&mut self, stored: &EventRecord) -> bool {
        let unread_lost = self
            .records
            .iter()
            .filter(|known| is_unstored_twin(known, stored) && is_unread(known))
            .count() as u32;
        let was_read = self
            .records
            .iter()
            .any(|known| is_unstored_twin(known, stored) && known.read);
        self.records
            .retain(|known| !is_unstored_twin(known, stored));
        self.unread = self.unread.saturating_sub(unread_lost);
        was_read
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

    /// The watermark "Mark all as read" sends: the highest stored id seen, so rows that
    /// arrive afterwards stay unread. `None` when nothing is unread or no stored id is known.
    pub fn mark_all_target(&self) -> Option<i64> {
        if self.unread == 0 {
            return None;
        }
        self.max_seen_stored_id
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
    fn mark_all_target_covers_a_backdated_row_with_a_higher_id() {
        let mut log = EventLog::default();
        let mut newer = record(5, EventKind::NetworkFirstSeen, Criticality::Event, false);
        newer.ts_unix_ms = 1_000;
        let mut backdated = record(6, EventKind::NetworkFirstSeen, Criticality::Event, false);
        backdated.ts_unix_ms = 500;
        log.replace(vec![newer, backdated]);
        log.set_unread(2);
        assert_eq!(log.mark_all_target(), Some(6));
        log.mark_all_read(6);
        assert_eq!(log.unread(), 0);
        assert!(log.records().iter().all(|record| record.read));
    }

    #[test]
    fn mark_all_target_tracks_a_higher_id_on_an_older_page() {
        let mut log = sample();
        let mut backdated = record(9, EventKind::NetworkFirstSeen, Criticality::Event, false);
        backdated.ts_unix_ms = 1;
        log.extend_older(vec![backdated]);
        assert_eq!(log.mark_all_target(), Some(9));
    }

    #[test]
    fn mark_all_target_needs_a_stored_id() {
        let mut log = EventLog::default();
        assert!(log.prepend(record(
            -1,
            EventKind::NetworkFirstSeen,
            Criticality::Event,
            false
        )));
        assert_eq!(log.unread(), 1);
        assert_eq!(log.mark_all_target(), None);
    }

    #[test]
    fn a_row_read_before_it_was_stored_stays_read_and_is_synced() {
        let mut log = sample();
        let mut unstored = record(-1, EventKind::InstallAdded, Criticality::Event, false);
        unstored.ts_unix_ms = 2_000_000_000_000;
        assert!(log.prepend(unstored.clone()));
        assert_eq!(log.unread(), 4);
        let target = log.mark_all_target().unwrap();
        log.mark_all_read(target);
        assert_eq!(log.unread(), 0);

        let mut stored = unstored;
        stored.id = 9;
        assert!(log.prepend(stored));
        assert_eq!(log.unread(), 0);
        assert!(log.get(9).unwrap().read);
        assert_eq!(log.take_pending_read_sync(), vec![9]);
        assert!(log.take_pending_read_sync().is_empty());
    }

    #[test]
    fn an_unread_unstored_row_is_not_synced_as_read() {
        let mut log = EventLog::default();
        let mut unstored = record(-1, EventKind::InstallAdded, Criticality::Event, false);
        unstored.ts_unix_ms = 2_000;
        log.prepend(unstored.clone());
        unstored.id = 9;
        log.prepend(unstored);
        assert_eq!(log.unread(), 1);
        assert!(log.take_pending_read_sync().is_empty());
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
    fn an_unstored_row_sorts_by_time_not_id() {
        let mut log = EventLog::default();
        let mut old = record(5, EventKind::InstallAdded, Criticality::Event, true);
        old.ts_unix_ms = 1_000;
        let mut fresh = record(-1, EventKind::InstallAdded, Criticality::Event, true);
        fresh.ts_unix_ms = 2_000;
        log.replace(vec![old]);
        assert!(log.prepend(fresh));
        assert_eq!(log.newest_id(), Some(-1));
        assert_eq!(log.records().last().map(|r| r.id), Some(5));
    }

    #[test]
    fn paging_continues_from_the_oldest_stored_id() {
        let mut log = EventLog::default();
        let mut stored = record(5, EventKind::InstallAdded, Criticality::Event, true);
        stored.ts_unix_ms = 1_000;
        let mut unstored = record(-1, EventKind::InstallAdded, Criticality::Event, true);
        unstored.ts_unix_ms = 2_000;
        log.replace(vec![stored, unstored]);
        assert_eq!(log.oldest_id(), Some(5));
        log.replace(vec![record(
            -2,
            EventKind::InstallAdded,
            Criticality::Event,
            true,
        )]);
        assert_eq!(log.oldest_id(), None);
    }

    #[test]
    fn the_stored_copy_replaces_the_unstored_one() {
        let mut log = EventLog::default();
        let mut unstored = record(-1, EventKind::InstallAdded, Criticality::Event, false);
        unstored.ts_unix_ms = 2_000;
        assert!(log.prepend(unstored.clone()));
        assert_eq!(log.unread(), 1);
        let mut stored = unstored;
        stored.id = 9;
        assert!(log.prepend(stored));
        assert_eq!(log.len(), 1);
        assert_eq!(log.newest_id(), Some(9));
        assert_eq!(log.unread(), 1);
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

    fn go_record(kind: EventKind, source_ref: Option<SourceRef>, title: &str) -> EventRecord {
        let mut record = record(7, kind, Criticality::Event, false);
        record.title = title.into();
        record.source_ref = source_ref;
        record
    }

    fn with_fields(mut record: EventRecord, fields: &[(&str, &str)]) -> EventRecord {
        record.fields = fields
            .iter()
            .map(|(key, value)| uplink_proto::events::EventField::new(*key, *value))
            .collect();
        record
    }

    fn target(record: &EventRecord) -> Option<GoToTarget> {
        GoToTarget::for_record(record)
    }

    #[test]
    fn installs_go_to_the_package_timeline_at_the_event_time() {
        let package = Some(SourceRef::InstallPackage { key: "k".into() });
        let named = with_fields(
            go_record(EventKind::InstallAdded, package.clone(), "Installed: Old"),
            &[(field::PACKAGE_NAME, "Foo")],
        );
        let expected = GoToTarget::Software {
            key: "k".into(),
            at_unix_ms: named.ts_unix_ms,
            name: "Foo".into(),
        };
        assert_eq!(target(&named), Some(expected));
        assert_eq!(target(&named).unwrap().label(), "Go to Software timeline");
        // Events stored before the name field only have the title.
        let old = go_record(
            EventKind::InstallFailed,
            package.clone(),
            "Install failed: Bar 2",
        );
        assert!(matches!(
            target(&old),
            Some(GoToTarget::Software { name, .. }) if name == "Bar 2"
        ));
        let bare = go_record(EventKind::InstallRemoved, package, "Gone");
        assert!(matches!(
            target(&bare),
            Some(GoToTarget::Software { name, .. }) if name == "k"
        ));
        let unscoped = go_record(EventKind::InstallAdded, None, "Installed: X");
        assert_eq!(target(&unscoped), None);
    }

    #[test]
    fn network_events_go_to_the_history_of_their_app_with_a_name() {
        let app = Some(SourceRef::NetworkApp {
            app_identity_id: "a1".into(),
        });
        let scope = |name: &str| {
            Some(GoToTarget::NetworkHistory(HistoryScope {
                app_identity_id: "a1".into(),
                display_name: name.into(),
            }))
        };
        let throughput = || {
            go_record(
                EventKind::NetworkThroughput,
                app.clone(),
                "High network throughput",
            )
        };
        let named = with_fields(throughput(), &[(field::APP_NAME, "Curl")]);
        assert_eq!(target(&named), scope("Curl"));
        assert_eq!(target(&named).unwrap().label(), "Go to Network history");
        for (kind, title, name) in [
            (EventKind::NetworkFirstSeen, "New network app: Wget", "Wget"),
            (
                EventKind::NetworkServiceFirstSeen,
                "New network service: Dnscache",
                "Dnscache",
            ),
        ] {
            assert_eq!(target(&go_record(kind, app.clone(), title)), scope(name));
        }
        let exe = with_fields(throughput(), &[(field::EXE_PATH, r"C:\tools\curl.exe")]);
        assert_eq!(target(&exe), scope("curl.exe"));
        assert_eq!(target(&throughput()), scope("a1"));
        let no_app = go_record(EventKind::NetworkFirstSeen, None, "New network app: X");
        assert_eq!(target(&no_app), None);
    }

    #[test]
    fn a_reachability_event_opens_its_incident_at_the_stored_time() {
        let record = go_record(
            EventKind::ReachabilityIncident,
            Some(SourceRef::ReachabilityTarget {
                target_id: "gw".into(),
            }),
            "Target down: gw",
        );
        assert_eq!(
            target(&record),
            Some(GoToTarget::Incident(IncidentLink {
                kind: ReachabilityEventKind::EndpointDown,
                target_id: "gw".into(),
                ts_unix_ms: record.ts_unix_ms,
            }))
        );
        assert_eq!(target(&record).unwrap().label(), "Go to incident");
    }

    #[test]
    fn update_service_and_version_events_go_where_they_are_shown() {
        let page = |kind: EventKind| match target(&go_record(kind, None, "t")) {
            Some(GoToTarget::Page(destination)) => Some(destination),
            _ => None,
        };
        let updates = page(EventKind::AgentUpdateAvailable).unwrap();
        assert_eq!(
            (updates.route, updates.tab),
            (Route::Settings, Some("updates"))
        );
        let service = page(EventKind::AgentServiceChanged).unwrap();
        assert_eq!(
            (service.route, service.tab),
            (Route::Settings, Some("service"))
        );
        assert_eq!(
            page(EventKind::AgentVersionChanged),
            Some(Destination::route(Route::About))
        );
    }

    #[test]
    fn hardware_events_go_to_the_matching_tab_and_slugs_exist() {
        let go = |class| target(&go_record(EventKind::HardwareChanged(class), None, "t"));
        let page = |class| match go(class) {
            Some(GoToTarget::Page(destination)) => destination,
            other => panic!("{class:?}: {other:?}"),
        };
        for class in [HardwareClass::Gpu, HardwareClass::Ram] {
            let destination = page(class);
            assert_eq!(
                (destination.route, destination.tab),
                (Route::Resources, Some("overview"))
            );
        }
        let nic = page(HardwareClass::Nic);
        assert_eq!((nic.route, nic.tab), (Route::Network, Some("live")));
        assert_eq!(go(HardwareClass::Monitor), None);
        // Storage is used once the Resources screen publishes it; until then the screen opens.
        let disk = page(HardwareClass::Disk);
        assert_eq!(disk.route, Route::Resources);
        let offered = crate::shell::destination::tab_slugs(Route::Resources).contains(&"storage");
        assert_eq!(disk.tab, offered.then_some("storage"));
        for (_, entry) in HARDWARE_DESTINATIONS {
            if let Some((route, tab)) = entry.filter(|(_, tab)| *tab != "storage") {
                assert_eq!(
                    Destination::with_tab(route, tab).tab,
                    Some(tab),
                    "{route:?}/{tab}"
                );
            }
        }
        assert_eq!(go(HardwareClass::Gpu).unwrap().label(), "Go to Resources");
        assert_eq!(go(HardwareClass::Nic).unwrap().label(), "Go to Network");
    }

    #[test]
    fn device_events_use_their_stored_class() {
        let device = |class: &str| {
            with_fields(
                go_record(EventKind::DeviceAdded, None, "Device added: x"),
                &[(field::DEVICE_CLASS, class)],
            )
        };
        assert!(matches!(target(&device("gpu")), Some(GoToTarget::Page(_))));
        for none in ["monitor", "usb", "other", "unknown"] {
            assert_eq!(target(&device(none)), None, "{none}");
        }
        let classless = go_record(EventKind::DeviceRemoved, None, "Device removed: x");
        assert_eq!(target(&classless), None);
    }

    #[test]
    fn events_without_a_screen_have_no_go_to() {
        for kind in [
            EventKind::SystemFileChanged,
            EventKind::EntityAction,
            EventKind::Other("future".into()),
        ] {
            assert_eq!(target(&go_record(kind, None, "t")), None);
        }
        let alert = go_record(
            EventKind::Other("future".into()),
            Some(SourceRef::Alert { alert_id: 1 }),
            "t",
        );
        assert_eq!(
            target(&alert),
            Some(GoToTarget::Page(Destination::route(Route::Alerts)))
        );
    }

    #[test]
    fn going_requests_the_scoped_navigation() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        GoToTarget::Software {
            key: "k".into(),
            at_unix_ms: 5,
            name: "Foo".into(),
        }
        .go(&mut ctx);
        assert_eq!(ctx.take_route_request(), Some(Route::Installs));
        assert_eq!(
            ctx.take_scope_request(),
            Some(RouteScope::InstallsPackage {
                key: "k".into(),
                at_unix_ms: Some(5)
            })
        );
        let scope = HistoryScope {
            app_identity_id: "a".into(),
            display_name: "Alpha".into(),
        };
        GoToTarget::NetworkHistory(scope.clone()).go(&mut ctx);
        assert_eq!(ctx.take_route_request(), Some(Route::Network));
        assert_eq!(
            ctx.take_scope_request(),
            Some(RouteScope::NetworkHistory(scope))
        );
        let link = IncidentLink {
            kind: ReachabilityEventKind::EndpointDown,
            target_id: "t".into(),
            ts_unix_ms: 9,
        };
        GoToTarget::Incident(link.clone()).go(&mut ctx);
        assert_eq!(ctx.take_route_request(), Some(Route::Reachability));
        assert_eq!(
            ctx.take_scope_request(),
            Some(RouteScope::ReachabilityIncident(link))
        );
        let live = Destination::with_tab(Route::Network, "live");
        GoToTarget::Page(live.clone()).go(&mut ctx);
        assert_eq!(ctx.take_route_request(), Some(Route::Network));
        assert_eq!(ctx.take_scope_request(), None);
        assert_eq!(ctx.take_tab_request(), Some(live));
    }
}
