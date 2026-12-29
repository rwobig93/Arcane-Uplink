//! Reachability screen: per-target status, target management with service checks, the live
//! path graph and mtr-style hop table, latency and loss history, and the incident log with
//! agent-rendered reports.
//!
//! The screen talks to the agent only while it is shown: becoming visible (or reconnecting
//! while visible) reloads everything and opens the `Runs` and `Events` topics; leaving closes
//! them. `Runs` is opened for every target so the status cards stay live; the path view keeps
//! the runs of the selected target.

pub mod client;
mod dialogs;
mod hop_actions;
pub mod hop_format;
pub mod hop_table;
pub mod model;
pub mod path_graph;
mod subscriptions;
pub mod target_editor;
#[cfg(test)]
mod tests;
mod update;
mod view;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::IpAddr;

use iced::Element;
use uplink_proto::query::SeriesPoint;
use uplink_proto::reachability::{
    HopBlameRecord, HopStat, IncidentAnalysis, ProbeModes, ProbeRun, ReachabilityCapabilities,
    ReachabilityEventRecord, ReportFormat, TargetStatus,
};

use self::client::{Failure, ReachabilityClient};
use self::hop_table::HopRow;
use self::model::export::{time_series_table, NamedSeries};
use self::model::hop_detail::{HopDetail, HopKey};
use self::model::incident_detail::IncidentDetail;
pub use self::model::incident_detail::IncidentLink;
pub use self::model::incident_events::EventKey;
use self::model::incident_events::IncidentFeed;
use self::model::incident_list::{IncidentFilter, IncidentScope};
use self::model::path_history::PathHistory;
use self::path_graph::PathGraph;
use self::target_editor::{TargetEdit, TargetEditor};
use crate::format::{ExportFormat, ExportTable};
use crate::kit::chart::{ChartKind, ChartState, ValueFormat, YAxis};
use crate::kit::context_area::ContextTrigger;
use crate::kit::export::ExportOutcome;
use crate::kit::range_picker::TimeRangePreset;
use crate::kit::search_field::matches;
use crate::kit::table::{Column, TableKey, TableMessage, TableState};
use crate::kit::tabs::{TabItem, TabsState};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;

pub(crate) const OWNER: &str = "reachability";
pub(crate) const STATUS_TAB: usize = 0;
pub(crate) const TARGETS_TAB: usize = 1;
pub(crate) const PATH_TAB: usize = 2;
pub(crate) const HISTORY_TAB: usize = 3;
pub(crate) const INCIDENTS_TAB: usize = 4;
/// Deep-link names of the tabs, in tab order.
pub const TAB_SLUGS: [&str; 5] = ["status", "targets", "path", "history", "incidents"];
/// Incident lookback for the blamed hop and path diff, independent of the incident log range.
const CONTEXT_RANGE: TimeRangePreset = TimeRangePreset::OneDay;
/// Lookback for the route change history, the longest the agent retains events.
const PATH_HISTORY_RANGE: TimeRangePreset = TimeRangePreset::OneYear;
/// Width the latency history request is sized for; the chart decimates anything denser.
const HISTORY_CHART_WIDTH: f32 = 1_200.0;
const HISTORY_MAX_POINTS: u32 = 2_000;

/// A value read from the agent.
#[derive(Debug, Clone, PartialEq)]
pub enum Loadable<T> {
    Idle,
    Loading,
    Ready(T),
    /// The agent does not serve it right now.
    Unavailable(String),
    Failed(String),
}

impl<T> Loadable<T> {
    fn from_result(result: Result<T, Failure>) -> Self {
        match result {
            Ok(value) => Self::Ready(value),
            Err(failure) if failure.is_unavailable() || failure.is_denied() => {
                Self::Unavailable(failure.message())
            }
            Err(failure) => Self::Failed(failure.message()),
        }
    }

    pub fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(value) => Some(value),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }

    /// Why there is no value, when that is not just "still loading".
    pub fn problem(&self) -> Option<&str> {
        match self {
            Self::Unavailable(reason) | Self::Failed(reason) => Some(reason),
            _ => None,
        }
    }
}

/// One entry of a target picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetChoice {
    pub id: String,
    pub name: String,
}

impl fmt::Display for TargetChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

/// One hop of the per-hop history picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HopChoice {
    pub ttl: u8,
    pub address: Option<IpAddr>,
}

impl fmt::Display for HopChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.address {
            Some(address) => write!(f, "Hop {} - {address}", self.ttl),
            None => write!(f, "Hop {} - unknown", self.ttl),
        }
    }
}

/// The target and range a history reply answers, so replies for a stale query are dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryQueryKey {
    pub target_id: String,
    pub range: TimeRangePreset,
}

pub struct State {
    client: ReachabilityClient,
    tabs: TabsState,
    tab_items: Vec<TabItem>,
    connected: bool,
    visible: bool,
    runs_sub: Option<u64>,
    events_sub: Option<u64>,
    /// Why a live topic stopped, until its next event.
    live_problem: Option<String>,

    capabilities: Option<ReachabilityCapabilities>,
    targets: Loadable<Vec<TargetStatus>>,
    target_choices: Vec<TargetChoice>,
    targets_inflight: bool,
    targets_dirty: bool,
    selected: Option<String>,

    latest_run: Option<ProbeRun>,
    rolling_hops: Loadable<Vec<HopStat>>,
    context: IncidentFeed,
    hop_rows: Vec<HopRow>,
    hop_columns: Vec<Column<HopRow, Message>>,
    hop_table: TableState,
    path_history: PathHistory,
    incident_detail: Option<IncidentDetail>,
    hop_detail: Option<HopDetail>,
    path_graph: PathGraph,

    history_range: TimeRangePreset,
    latency: Loadable<Vec<SeriesPoint>>,
    runs: Loadable<Vec<ProbeRun>>,
    loss_points: Vec<SeriesPoint>,
    history_hop: Option<HopChoice>,
    hop_choices: Vec<HopChoice>,
    latency_chart: ChartState,
    loss_chart: ChartState,
    hop_latency_chart: ChartState,
    hop_loss_chart: ChartState,
    hop_latency_points: usize,
    hop_loss_points: usize,

    incidents_range: TimeRangePreset,
    incidents: IncidentFeed,
    incidents_status: Loadable<()>,
    report_busy: Option<(EventKey, ReportFormat)>,
    report_errors: HashMap<EventKey, String>,
    /// Format of the last failed save of each incident, for its Retry button.
    report_retry: HashMap<EventKey, ReportFormat>,
    /// Where each incident report was last saved, for its "Show in folder" button.
    saved_reports: HashMap<EventKey, std::path::PathBuf>,
    incident_filter: IncidentFilter,
    /// The target the Incidents tab is narrowed to; `None` is every target.
    incident_target: Option<String>,

    editor: Option<TargetEditor>,
    running: HashSet<String>,
    pending_delete: Option<TargetChoice>,
    deleting: bool,
    /// Table exports whose save dialog or write has not ended.
    exports: u32,
    /// Filter query of the Status and Targets tabs; cleared when the tab changes.
    filter: String,
}

#[derive(Debug, Clone)]
pub enum Message {
    Activity {
        connected: bool,
        visible: bool,
    },
    /// Redraws the pulsing status dot of a down target.
    Pulse(std::time::Instant),
    Pillar(PillarEvent),
    Escape,
    Tab(usize),
    Filter(String),
    Select(String),
    SelectChoice(TargetChoice),

    CapabilitiesLoaded(Result<ReachabilityCapabilities, Failure>),
    TargetsLoaded(Result<Vec<TargetStatus>, Failure>),
    RollingHopsLoaded(String, Result<Vec<HopStat>, Failure>),
    ContextLoaded(String, Result<Vec<ReachabilityEventRecord>, Failure>),
    OpenPathHistory,
    ClosePathHistory,
    PathHistoryLoaded(String, Result<Vec<ReachabilityEventRecord>, Failure>),
    PathHistoryPage(usize),
    /// Expands or collapses the route change stamped `ts_unix_ms`.
    TogglePathChange(i64),
    HopTable(TableMessage),
    HopTableKey(TableKey),
    /// A right press on a graph node, with the window position of the press.
    HopMenu(u8, Option<IpAddr>, iced::Point),
    /// Shows the History tab with the charts narrowed to one hop.
    ShowHopHistory(u8, Option<IpAddr>),

    HistoryRange(TimeRangePreset),
    LatencyLoaded(HistoryQueryKey, Result<Vec<SeriesPoint>, Failure>),
    RunsLoaded(HistoryQueryKey, Result<Vec<ProbeRun>, Failure>),
    HistoryHop(HopChoice),
    ExportHistory(ExportFormat),

    IncidentsRange(TimeRangePreset),
    IncidentsLoaded(
        TimeRangePreset,
        Result<Vec<ReachabilityEventRecord>, Failure>,
    ),
    ExportIncidents(ExportFormat),
    IncidentTarget(Option<String>),
    IncidentScopeChanged(IncidentScope),
    ToggleIncidentKind(uplink_proto::reachability::ReachabilityEventKind),
    /// Opens the context menu of one incident row.
    IncidentMenu(IncidentLink, ContextTrigger),
    /// Selects a target and shows its path and hops.
    ShowTargetPath(String),
    RevealReport(std::path::PathBuf),
    Revealed(
        Result<uplink_host::shell_actions::Outcome, uplink_host::shell_actions::ShellActionError>,
    ),
    SaveReport(EventKey, ReportFormat),
    ReportSaved(EventKey, Result<ExportOutcome, Failure>),
    /// Opens the incident dialog on the Incidents tab; the entry point other screens use.
    OpenIncident(IncidentLink),
    CloseIncident,
    IncidentLoaded(IncidentLink, Result<Vec<ReachabilityEventRecord>, Failure>),
    IncidentFollowingLoaded(IncidentLink, Result<Vec<ReachabilityEventRecord>, Failure>),
    IncidentAnalysisLoaded(IncidentLink, Result<Option<IncidentAnalysis>, Failure>),
    /// Closes the incident dialog and shows the full incident list.
    ShowIncidentList,
    /// Opens the hop dialog for the hop an incident blames.
    OpenIncidentHop(String, u8, Option<IpAddr>),
    OpenHop(u8, Option<IpAddr>),
    CloseHop,
    HopAnalysisLoaded(HopKey, Result<Option<IncidentAnalysis>, Failure>),
    HopHistoryLoaded(HopKey, Result<Vec<HopBlameRecord>, Failure>),
    HopHistoryPage(usize),

    ExportTargets(ExportFormat),
    Exported(ExportOutcome),
    AddTarget,
    EditTarget(String),
    Editor(TargetEdit),
    SaveTarget,
    TargetSaved(Result<(), Failure>),
    CloseEditor,
    RunNow(String),
    RunRequested(String, Result<(), Failure>),
    DeleteTarget(String),
    ConfirmDelete,
    CancelDelete,
    TargetDeleted(Result<(), Failure>),
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("selected", &self.selected)
            .field("targets", &self.targets)
            .field("tab", &self.tabs.selected())
            .finish_non_exhaustive()
    }
}

impl State {
    /// An open dialog, a delete, a report or export, or a target being edited.
    pub fn blocks_restart(&self) -> bool {
        self.editor.is_some()
            || self.pending_delete.is_some()
            || self.deleting
            || self.incident_detail.is_some()
            || self.hop_detail.is_some()
            || self.path_history.is_open()
            || self.report_busy.is_some()
            || self.exports > 0
    }

    pub fn new(ctx: &AppCtx) -> Self {
        let latency_chart = ChartState::new(ChartKind::Area)
            .with_y_axis(YAxis::AutoFromZero)
            .with_value_format(ValueFormat::new(|v| format!("{v:.1} ms")));
        let loss_chart = ChartState::new(ChartKind::Line)
            .with_y_axis(YAxis::Fixed {
                min: 0.0,
                max: 100.0,
            })
            .with_value_format(ValueFormat::new(|v| format!("{v:.0}%")));
        let hop_latency_chart = ChartState::new(ChartKind::Line)
            .with_y_axis(YAxis::AutoFromZero)
            .with_value_format(ValueFormat::new(|v| format!("{v:.1} ms")));
        let hop_loss_chart = ChartState::new(ChartKind::Line)
            .with_y_axis(YAxis::Fixed {
                min: 0.0,
                max: 100.0,
            })
            .with_value_format(ValueFormat::new(|v| format!("{v:.0}%")));
        Self {
            client: ReachabilityClient::new(ctx.host.clone()),
            tabs: TabsState::new(STATUS_TAB),
            tab_items: vec![
                TabItem::new("Status"),
                TabItem::new("Targets"),
                TabItem::new("Path & hops"),
                TabItem::new("History"),
                TabItem::new("Incidents"),
            ],
            connected: false,
            visible: false,
            runs_sub: None,
            events_sub: None,
            live_problem: None,
            capabilities: None,
            targets: Loadable::Idle,
            target_choices: Vec::new(),
            targets_inflight: false,
            targets_dirty: false,
            selected: None,
            latest_run: None,
            rolling_hops: Loadable::Idle,
            context: IncidentFeed::default(),
            hop_rows: Vec::new(),
            hop_columns: hop_table::columns(),
            hop_table: {
                let mut table = TableState::default();
                table.set_row_context(true);
                table
            },
            path_history: PathHistory::default(),
            incident_detail: None,
            hop_detail: None,
            path_graph: PathGraph::new(),
            history_range: TimeRangePreset::OneHour,
            latency: Loadable::Idle,
            runs: Loadable::Idle,
            loss_points: Vec::new(),
            history_hop: None,
            hop_choices: Vec::new(),
            latency_chart,
            loss_chart,
            hop_latency_chart,
            hop_loss_chart,
            hop_latency_points: 0,
            hop_loss_points: 0,
            incidents_range: TimeRangePreset::OneDay,
            incidents: IncidentFeed::default(),
            incidents_status: Loadable::Idle,
            report_busy: None,
            report_errors: HashMap::new(),
            report_retry: HashMap::new(),
            saved_reports: HashMap::new(),
            incident_filter: IncidentFilter::default(),
            incident_target: None,
            editor: None,
            running: HashSet::new(),
            pending_delete: None,
            deleting: false,
            exports: 0,
            filter: String::new(),
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        view::screen(self, ctx)
    }

    /// The open dialog, which the shell draws over the whole window.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        view::dialog(self, ctx)
    }

    fn target(&self, id: &str) -> Option<&TargetStatus> {
        self.targets
            .ready()
            .and_then(|t| t.iter().find(|s| s.target.id == id))
    }

    fn selected_target(&self) -> Option<&TargetStatus> {
        self.selected.as_deref().and_then(|id| self.target(id))
    }

    fn configured_count(&self) -> usize {
        self.targets.ready().map_or(0, Vec::len)
    }

    /// The targets whose name or host match the filter, in list order.
    fn filtered_targets(&self) -> Vec<&TargetStatus> {
        self.targets
            .ready()
            .map(|targets| {
                targets
                    .iter()
                    .filter(|s| {
                        matches(
                            &self.filter,
                            &format!("{} {}", s.target.name, s.target.host),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn probe_modes(&self) -> Option<&ProbeModes> {
        self.capabilities.as_ref().map(|c| &c.probe_modes_available)
    }

    /// The hops on screen: the rolling window, or the latest run's own hops until the window
    /// has accumulated.
    fn displayed_hops(&self) -> &[HopStat] {
        match self.rolling_hops.ready() {
            Some(rolling) if !rolling.is_empty() => rolling,
            _ => self.latest_run.as_ref().map_or(&[], |run| &run.hops),
        }
    }

    fn history_key(&self) -> Option<HistoryQueryKey> {
        self.selected.clone().map(|target_id| HistoryQueryKey {
            target_id,
            range: self.history_range,
        })
    }

    /// RTT and loss joined on timestamp.
    fn history_table(&self) -> ExportTable {
        let latency = self.latency.ready().map(Vec::as_slice).unwrap_or_default();
        time_series_table(&[
            NamedSeries {
                label: "rtt_ms",
                points: latency,
            },
            NamedSeries {
                label: "loss_pct",
                points: &self.loss_points,
            },
        ])
    }

    fn history_is_empty(&self) -> bool {
        self.latency.ready().is_none_or(Vec::is_empty) && self.loss_points.is_empty()
    }
}

#[cfg(test)]
impl State {
    /// Opens a dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self, ctx: &mut AppCtx) -> Message {
        let _ = self.update(Message::AddTarget, ctx);
        Message::CloseEditor
    }
}
