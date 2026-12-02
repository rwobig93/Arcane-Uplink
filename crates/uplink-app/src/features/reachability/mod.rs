//! Reachability screen: per-target status, target management with service checks, the live
//! path graph and mtr-style hop table, latency and loss history, and the incident log with
//! agent-rendered reports.
//!
//! The screen talks to the agent only while it is shown: becoming visible (or reconnecting
//! while visible) reloads everything and opens the `Runs` and `Events` topics; leaving closes
//! them. `Runs` is opened for every target so the status cards stay live; the path view keeps
//! the runs of the selected target.

pub mod client;
pub mod hop_format;
pub mod hop_table;
pub mod model;
pub mod path_graph;
pub mod target_editor;
mod view;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::IpAddr;
use std::time::Instant;

use iced::futures::{stream, Stream, StreamExt};
use iced::{keyboard, Element, Subscription, Task};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::query::{SeriesPoint, UnixMs};
use uplink_proto::reachability::{
    Event, HopStat, ProbeModes, ProbeRun, ReachabilityCapabilities, ReachabilityEventRecord,
    ReportFormat, TargetState, TargetStatus, Topic,
};

use self::client::{fetch_and_save_report, Failure, ReachabilityClient, StreamMessage};
use self::hop_table::HopRow;
use self::model::export::{incidents_table, targets_table, time_series_table, NamedSeries};
use self::model::incident_events::{
    latest_blamed_hop, latest_path_change, live_incident_record, EventKey, IncidentFeed,
};
use self::model::path_layout::compute_path_layout;
use self::model::runs_history::{
    hop_latency_history_from_runs, hop_loss_history_from_runs, loss_history_from_runs,
};
use self::path_graph::PathGraph;
use self::target_editor::{TargetEdit, TargetEditor};
use crate::features::Route;
use crate::format::{ExportFormat, ExportTable};
use crate::kit::badge::Tone;
use crate::kit::chart::{
    ChartData, ChartKind, ChartState, PointCountOptions, Series, ValueFormat, YAxis,
};
use crate::kit::export::{save_export, ExportOutcome};
use crate::kit::last_updated::now_ms;
use crate::kit::modal;
use crate::kit::range_picker::TimeRangePreset;
use crate::kit::table::{Column, TableMessage, TableState};
use crate::kit::tabs::{TabItem, TabsState};
use crate::kit::toast::ToastOptions;
use crate::motion::{frames, Animate, MotionClock};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;

const OWNER: &str = "reachability";
pub(crate) const STATUS_TAB: usize = 0;
pub(crate) const TARGETS_TAB: usize = 1;
pub(crate) const PATH_TAB: usize = 2;
pub(crate) const HISTORY_TAB: usize = 3;
pub(crate) const INCIDENTS_TAB: usize = 4;
/// Incident lookback for the blamed hop and path diff, independent of the incident log range.
const CONTEXT_RANGE: TimeRangePreset = TimeRangePreset::OneDay;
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
            Err(failure) if failure.is_unavailable() || failure == Failure::Denied => {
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

    editor: Option<TargetEditor>,
    running: HashSet<String>,
    pending_delete: Option<TargetChoice>,
    deleting: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    Activity {
        connected: bool,
        visible: bool,
    },
    Pillar(PillarEvent),
    Frame(Instant),
    Escape,
    Tab(usize),
    Select(String),
    SelectChoice(TargetChoice),

    CapabilitiesLoaded(Result<ReachabilityCapabilities, Failure>),
    TargetsLoaded(Result<Vec<TargetStatus>, Failure>),
    RollingHopsLoaded(String, Result<Vec<HopStat>, Failure>),
    ContextLoaded(String, Result<Vec<ReachabilityEventRecord>, Failure>),
    HopTable(TableMessage),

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
    SaveReport(EventKey, ReportFormat),
    ReportSaved(EventKey, Result<ExportOutcome, Failure>),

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
            hop_table: TableState::default(),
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
            editor: None,
            running: HashSet::new(),
            pending_delete: None,
            deleting: false,
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Activity { connected, visible } => self.on_activity(connected, visible, ctx),
            Message::Pillar(event) => self.on_pillar(event, ctx),
            Message::Frame(_) => Task::none(),
            Message::Escape => {
                if self.pending_delete.is_some() && !self.deleting {
                    self.pending_delete = None;
                } else if self.editor.as_ref().is_some_and(|e| !e.saving) {
                    self.editor = None;
                }
                Task::none()
            }
            Message::Tab(index) => {
                self.tabs.select(index, &ctx.clock);
                if index == HISTORY_TAB {
                    return self.load_history();
                }
                Task::none()
            }
            Message::Select(id) => self.select(Some(id), ctx),
            Message::SelectChoice(choice) => self.select(Some(choice.id), ctx),

            Message::CapabilitiesLoaded(result) => {
                self.capabilities = result.ok();
                Task::none()
            }
            Message::TargetsLoaded(result) => self.on_targets(result, ctx),
            Message::RollingHopsLoaded(target_id, result) => {
                if self.selected.as_deref() == Some(target_id.as_str()) {
                    self.rolling_hops = Loadable::from_result(result);
                    self.recompute_path(&ctx.clock);
                }
                Task::none()
            }
            Message::ContextLoaded(target_id, result) => {
                if self.context.target() == Some(target_id.as_str()) {
                    if let Ok(records) = result {
                        self.context.set_history(records);
                        self.recompute_path(&ctx.clock);
                    }
                }
                Task::none()
            }
            Message::HopTable(message) => {
                self.hop_table
                    .update(message, &self.hop_rows, &self.hop_columns);
                Task::none()
            }

            Message::HistoryRange(range) => {
                self.history_range = range;
                self.load_history()
            }
            Message::LatencyLoaded(key, result) => {
                if self.history_key().as_ref() == Some(&key) {
                    self.latency = Loadable::from_result(result);
                    self.refresh_history_charts(&ctx.clock);
                }
                Task::none()
            }
            Message::RunsLoaded(key, result) => {
                if self.history_key().as_ref() == Some(&key) {
                    self.runs = Loadable::from_result(result);
                    self.loss_points = self
                        .runs
                        .ready()
                        .map(|runs| loss_history_from_runs(runs))
                        .unwrap_or_default();
                    self.refresh_history_charts(&ctx.clock);
                }
                Task::none()
            }
            Message::HistoryHop(choice) => {
                self.history_hop = Some(choice);
                self.refresh_history_charts(&ctx.clock);
                Task::none()
            }
            Message::ExportHistory(format) => {
                let Some(id) = self.selected.clone() else {
                    return Task::none();
                };
                let table = self.history_table();
                export(table, format!("reachability-history-{id}"), format)
            }

            Message::IncidentsRange(range) => {
                self.incidents_range = range;
                self.load_incidents()
            }
            Message::IncidentsLoaded(range, result) => {
                if range == self.incidents_range {
                    match result {
                        Ok(records) => {
                            self.incidents.set_history(records);
                            self.incidents_status = Loadable::Ready(());
                        }
                        Err(failure) => self.incidents_status = Loadable::from_result(Err(failure)),
                    }
                }
                Task::none()
            }
            Message::ExportIncidents(format) => export(
                incidents_table(self.incidents.records()),
                "reachability-incidents".into(),
                format,
            ),
            Message::SaveReport(key, format) => {
                if self.report_busy.is_some() {
                    return Task::none();
                }
                self.report_errors.remove(&key);
                self.report_busy = Some((key.clone(), format));
                let client = self.client.clone();
                Task::perform(
                    fetch_and_save_report(client, key.clone(), format),
                    move |result| Message::ReportSaved(key, result),
                )
            }
            Message::ReportSaved(key, result) => {
                self.report_busy = None;
                match result {
                    Ok(ExportOutcome::Saved(path)) => {
                        ctx.toast(
                            ToastOptions::new(path.display().to_string())
                                .title("Incident report saved")
                                .tone(Tone::Success),
                        );
                    }
                    Ok(ExportOutcome::Cancelled) => {}
                    Ok(ExportOutcome::Failed(reason)) => {
                        self.report_errors.insert(key, reason);
                    }
                    Err(failure) => {
                        self.report_errors.insert(key, failure.message());
                    }
                }
                Task::none()
            }

            Message::ExportTargets(format) => {
                let targets = self.targets.ready().map(Vec::as_slice).unwrap_or_default();
                export(
                    targets_table(targets),
                    "reachability-targets".into(),
                    format,
                )
            }
            Message::Exported(outcome) => {
                if let Some(toast) = outcome.toast() {
                    ctx.toast(toast);
                }
                Task::none()
            }
            Message::AddTarget => {
                self.editor = Some(TargetEditor::blank());
                Task::none()
            }
            Message::EditTarget(id) => {
                if let Some(status) = self.target(&id) {
                    self.editor = Some(TargetEditor::edit(&status.target));
                }
                Task::none()
            }
            Message::Editor(edit) => {
                if let Some(editor) = &mut self.editor {
                    editor.apply(edit);
                }
                Task::none()
            }
            Message::SaveTarget => {
                let modes = self.probe_modes().copied();
                let configured = self.configured_count();
                let Some(editor) = &mut self.editor else {
                    return Task::none();
                };
                match editor.submit(modes.as_ref(), configured) {
                    Some(target) => Task::perform(
                        self.client.clone().upsert_target(target),
                        Message::TargetSaved,
                    ),
                    None => Task::none(),
                }
            }
            Message::TargetSaved(result) => {
                let Some(editor) = &mut self.editor else {
                    return Task::none();
                };
                editor.saving = false;
                match result {
                    Ok(()) => {
                        let created = editor.is_new();
                        self.editor = None;
                        ctx.toast(
                            ToastOptions::new(if created {
                                "Target added"
                            } else {
                                "Target saved"
                            })
                            .tone(Tone::Success),
                        );
                        self.reload_targets()
                    }
                    Err(failure) => {
                        editor.error = Some(failure);
                        Task::none()
                    }
                }
            }
            Message::CloseEditor => {
                if self.editor.as_ref().is_some_and(|e| !e.saving) {
                    self.editor = None;
                }
                Task::none()
            }
            Message::RunNow(id) => {
                if !self.running.insert(id.clone()) {
                    return Task::none();
                }
                let client = self.client.clone();
                Task::perform(client.run_now(id.clone()), move |result| {
                    Message::RunRequested(id, result)
                })
            }
            Message::RunRequested(id, result) => {
                self.running.remove(&id);
                match result {
                    Ok(()) => {
                        ctx.toast(
                            ToastOptions::new("Results arrive when the run completes.")
                                .title("Run requested")
                                .tone(Tone::Info),
                        );
                    }
                    Err(failure) => failure_toast(ctx, "Could not start a run", &failure),
                }
                Task::none()
            }
            Message::DeleteTarget(id) => {
                self.pending_delete = self.target_choices.iter().find(|c| c.id == id).cloned();
                Task::none()
            }
            Message::ConfirmDelete => {
                let Some(choice) = &self.pending_delete else {
                    return Task::none();
                };
                if self.deleting {
                    return Task::none();
                }
                self.deleting = true;
                Task::perform(
                    self.client.clone().remove_target(choice.id.clone()),
                    Message::TargetDeleted,
                )
            }
            Message::CancelDelete => {
                if !self.deleting {
                    self.pending_delete = None;
                }
                Task::none()
            }
            Message::TargetDeleted(result) => {
                self.deleting = false;
                let name = self
                    .pending_delete
                    .take()
                    .map(|c| c.name)
                    .unwrap_or_default();
                match result {
                    Ok(()) => {
                        ctx.toast(ToastOptions::new(format!("Deleted {name}")).tone(Tone::Success));
                        self.reload_targets()
                    }
                    Err(failure) => {
                        failure_toast(ctx, "Could not delete the target", &failure);
                        Task::none()
                    }
                }
            }
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        view::screen(self, ctx)
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let connected = matches!(ctx.connection, ConnectionStatus::Connected { .. });
        let visible = ctx.route == Route::Reachability;
        let escape = if self.editor.is_some() || self.pending_delete.is_some() {
            iced::event::listen_with(escape_pressed)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            Subscription::run_with((connected, visible), activity_changes),
            ctx.pillars.subscription_for(OWNER).map(Message::Pillar),
            frames(visible && self.needs_frames(&ctx.clock)).map(Message::Frame),
            escape,
        ])
    }

    fn needs_frames(&self, clock: &MotionClock) -> bool {
        if self.tabs.is_animating(clock) {
            return true;
        }
        match self.tabs.selected() {
            STATUS_TAB => !clock.reduced() && self.has_down_target(),
            PATH_TAB => self.path_graph.needs_frames(clock),
            HISTORY_TAB => clock.any_active([
                &self.latency_chart as &dyn Animate,
                &self.loss_chart,
                &self.hop_latency_chart,
                &self.hop_loss_chart,
            ]),
            _ => false,
        }
    }

    fn has_down_target(&self) -> bool {
        self.targets
            .ready()
            .is_some_and(|t| t.iter().any(|s| s.state == TargetState::Down))
    }

    fn on_activity(&mut self, connected: bool, visible: bool, ctx: &mut AppCtx) -> Task<Message> {
        let changed = connected != self.connected || visible != self.visible;
        self.connected = connected;
        self.visible = visible;
        if !changed {
            return Task::none();
        }
        self.close_subscriptions();
        if !visible {
            return Task::none();
        }
        if connected {
            let _guard = ctx.runtime.enter();
            self.runs_sub = self
                .client
                .subscribe(OWNER, &Topic::Runs { target_id: None });
            self.events_sub = self.client.subscribe(OWNER, &Topic::Events);
            self.live_problem = None;
        }
        self.reload_all()
    }

    fn close_subscriptions(&mut self) {
        for id in [self.runs_sub.take(), self.events_sub.take()]
            .into_iter()
            .flatten()
        {
            self.client.unsubscribe(id);
        }
    }

    fn reload_all(&mut self) -> Task<Message> {
        let mut tasks = vec![
            Task::perform(
                self.client.clone().capabilities(),
                Message::CapabilitiesLoaded,
            ),
            self.reload_targets(),
            self.load_incidents(),
        ];
        if let Some(id) = self.selected.clone() {
            tasks.push(self.load_path(id));
            if self.tabs.selected() == HISTORY_TAB {
                tasks.push(self.load_history());
            }
        }
        Task::batch(tasks)
    }

    fn reload_targets(&mut self) -> Task<Message> {
        if self.targets_inflight {
            self.targets_dirty = true;
            return Task::none();
        }
        self.targets_inflight = true;
        if matches!(self.targets, Loadable::Idle) {
            self.targets = Loadable::Loading;
        }
        Task::perform(self.client.clone().targets(), Message::TargetsLoaded)
    }

    fn on_targets(
        &mut self,
        result: Result<Vec<TargetStatus>, Failure>,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        self.targets_inflight = false;
        let mut tasks = Vec::new();
        match result {
            Ok(targets) => {
                self.target_choices = targets
                    .iter()
                    .map(|s| TargetChoice {
                        id: s.target.id.clone(),
                        name: s.target.name.clone(),
                    })
                    .collect();
                let keep = self
                    .selected
                    .as_ref()
                    .filter(|id| targets.iter().any(|s| &s.target.id == *id))
                    .cloned();
                let first = targets.first().map(|s| s.target.id.clone());
                self.targets = Loadable::Ready(targets);
                match keep {
                    Some(_) => {
                        // A first run can arrive through a reload rather than the live topic.
                        if self.latest_run.is_none() {
                            self.latest_run =
                                self.selected_target().and_then(|s| s.last_run.clone());
                            if self.latest_run.is_some() {
                                self.recompute_path(&ctx.clock);
                            }
                        }
                        self.refresh_hop_choices();
                    }
                    None => tasks.push(self.select(first, ctx)),
                }
            }
            // A transient failure keeps the list on screen; an absent agent does not.
            Err(failure)
                if self.targets.ready().is_some()
                    && !failure.is_unavailable()
                    && failure != Failure::Denied =>
            {
                tracing::debug!(?failure, "reachability target refresh failed");
            }
            Err(failure) => self.targets = Loadable::from_result(Err(failure)),
        }
        if std::mem::take(&mut self.targets_dirty) {
            tasks.push(self.reload_targets());
        }
        Task::batch(tasks)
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

    fn probe_modes(&self) -> Option<&ProbeModes> {
        self.capabilities.as_ref().map(|c| &c.probe_modes_available)
    }

    /// Switches the target the path and history views follow.
    fn select(&mut self, id: Option<String>, ctx: &mut AppCtx) -> Task<Message> {
        if id == self.selected {
            return Task::none();
        }
        self.selected = id.clone();
        self.latest_run = self.selected_target().and_then(|s| s.last_run.clone());
        self.rolling_hops = Loadable::Idle;
        self.context.reset(id.clone());
        self.path_graph.clear();
        self.hop_table.select(None);
        self.history_hop = None;
        self.latency = Loadable::Idle;
        self.runs = Loadable::Idle;
        self.loss_points.clear();
        self.refresh_hop_choices();
        self.recompute_path(&ctx.clock);
        self.refresh_history_charts(&ctx.clock);
        let Some(id) = id else {
            return Task::none();
        };
        let mut tasks = vec![self.load_path(id)];
        if self.tabs.selected() == HISTORY_TAB {
            tasks.push(self.load_history());
        }
        Task::batch(tasks)
    }

    fn load_path(&mut self, target_id: String) -> Task<Message> {
        if matches!(self.rolling_hops, Loadable::Idle) {
            self.rolling_hops = Loadable::Loading;
        }
        let now = now_ms_i64();
        let rolling_id = target_id.clone();
        let context_id = target_id.clone();
        Task::batch([
            Task::perform(
                self.client.clone().rolling_hops(target_id.clone()),
                move |r| Message::RollingHopsLoaded(rolling_id, r),
            ),
            Task::perform(
                self.client
                    .clone()
                    .events(Some(target_id), CONTEXT_RANGE.window_ending_at(now)),
                move |r| Message::ContextLoaded(context_id, r),
            ),
        ])
    }

    fn refresh_rolling_hops(&self, target_id: String) -> Task<Message> {
        let id = target_id.clone();
        Task::perform(self.client.clone().rolling_hops(target_id), move |r| {
            Message::RollingHopsLoaded(id, r)
        })
    }

    /// The hops on screen: the rolling window, or the latest run's own hops until the window
    /// has accumulated.
    fn displayed_hops(&self) -> &[HopStat] {
        match self.rolling_hops.ready() {
            Some(rolling) if !rolling.is_empty() => rolling,
            _ => self.latest_run.as_ref().map_or(&[], |run| &run.hops),
        }
    }

    fn recompute_path(&mut self, clock: &MotionClock) {
        let Some(target_id) = self.selected.clone() else {
            self.hop_rows.clear();
            self.hop_table.apply(&self.hop_rows, &self.hop_columns);
            self.path_graph.clear();
            return;
        };
        let records = self.context.records();
        let blamed = latest_blamed_hop(records, &target_id).cloned();
        let change = latest_path_change(records, &target_id);
        let hops = self.displayed_hops().to_vec();
        self.hop_rows = HopRow::rows(&hops, blamed.as_ref());
        self.hop_table.apply(&self.hop_rows, &self.hop_columns);
        if hops.is_empty() {
            self.path_graph.clear();
        } else {
            self.path_graph.set_layout(
                compute_path_layout(&hops, blamed.as_ref(), change.as_ref()),
                clock,
            );
        }
    }

    fn history_key(&self) -> Option<HistoryQueryKey> {
        self.selected.clone().map(|target_id| HistoryQueryKey {
            target_id,
            range: self.history_range,
        })
    }

    fn load_history(&mut self) -> Task<Message> {
        let Some(key) = self.history_key() else {
            return Task::none();
        };
        let window = key.range.window_ending_at(now_ms_i64());
        let options = PointCountOptions {
            max_points: Some(HISTORY_MAX_POINTS),
            ..PointCountOptions::default()
        };
        let max_points = key.range.point_count(HISTORY_CHART_WIDTH, &options);
        self.latency = Loadable::Loading;
        self.runs = Loadable::Loading;
        let latency_key = key.clone();
        let runs_key = key.clone();
        Task::batch([
            Task::perform(
                self.client
                    .clone()
                    .latency_history(key.target_id.clone(), window, max_points),
                move |r| Message::LatencyLoaded(latency_key, r),
            ),
            Task::perform(self.client.clone().runs(key.target_id, window), move |r| {
                Message::RunsLoaded(runs_key, r)
            }),
        ])
    }

    /// Per-hop picker entries: the selected target's latest run.
    fn refresh_hop_choices(&mut self) {
        self.hop_choices = self
            .selected_target()
            .and_then(|s| s.last_run.as_ref())
            .map(|run| {
                run.hops
                    .iter()
                    .map(|h| HopChoice {
                        ttl: h.ttl,
                        address: h.address,
                    })
                    .collect()
            })
            .unwrap_or_default();
        if self
            .history_hop
            .is_some_and(|hop| !self.hop_choices.contains(&hop))
        {
            self.history_hop = None;
        }
    }

    fn refresh_history_charts(&mut self, clock: &MotionClock) {
        let window = self.history_range.window_ending_at(now_ms_i64());
        let empty: &[SeriesPoint] = &[];
        let latency = self.latency.ready().map_or(empty, Vec::as_slice);
        set_series(&mut self.latency_chart, "RTT (ms)", latency, window, clock);
        set_series(
            &mut self.loss_chart,
            "Loss %",
            &self.loss_points,
            window,
            clock,
        );
        let (hop_latency, hop_loss) = match (self.runs.ready(), self.history_hop) {
            (Some(runs), Some(hop)) => (
                hop_latency_history_from_runs(runs, hop.ttl, hop.address),
                hop_loss_history_from_runs(runs, hop.ttl, hop.address),
            ),
            _ => (Vec::new(), Vec::new()),
        };
        self.hop_latency_points = hop_latency.len();
        self.hop_loss_points = hop_loss.len();
        set_series(
            &mut self.hop_latency_chart,
            "RTT (ms)",
            &hop_latency,
            window,
            clock,
        );
        set_series(&mut self.hop_loss_chart, "Loss %", &hop_loss, window, clock);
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

    fn load_incidents(&mut self) -> Task<Message> {
        self.incidents.reset(None);
        self.incidents_status = Loadable::Loading;
        let range = self.incidents_range;
        Task::perform(
            self.client
                .clone()
                .events(None, range.window_ending_at(now_ms_i64())),
            move |r| Message::IncidentsLoaded(range, r),
        )
    }

    fn on_pillar(&mut self, event: PillarEvent, ctx: &mut AppCtx) -> Task<Message> {
        let from_runs = self.runs_sub == Some(event.subscription);
        let from_events = self.events_sub == Some(event.subscription);
        if !from_runs && !from_events {
            return Task::none();
        }
        match StreamMessage::parse(&event.data) {
            StreamMessage::Event(Event::Run(run)) if from_runs => {
                self.live_problem = None;
                self.on_run(*run, ctx)
            }
            StreamMessage::Event(event) if from_events => {
                self.live_problem = None;
                match live_incident_record(&event) {
                    Some(record) => {
                        let record = record.clone();
                        self.on_incident(&record, ctx)
                    }
                    // A legacy payload has no summary to render: refetch instead.
                    None => {
                        let mut tasks = vec![self.load_incidents()];
                        if let Some(id) = self.selected.clone() {
                            self.context.reset(Some(id.clone()));
                            tasks.push(self.load_path(id));
                        }
                        Task::batch(tasks)
                    }
                }
            }
            StreamMessage::Degraded(_) => {
                self.live_problem = Some(Failure::NotConnected.message());
                Task::none()
            }
            StreamMessage::Error(failure) => {
                self.live_problem = Some(failure.message());
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn on_run(&mut self, run: ProbeRun, ctx: &mut AppCtx) -> Task<Message> {
        if let Loadable::Ready(targets) = &mut self.targets {
            if let Some(status) = targets.iter_mut().find(|s| s.target.id == run.target_id) {
                status.last_run = Some(run.clone());
            }
        }
        let mut tasks = vec![self.reload_targets()];
        if self.selected.as_deref() == Some(run.target_id.as_str()) {
            let target_id = run.target_id.clone();
            self.latest_run = Some(run);
            self.refresh_hop_choices();
            self.recompute_path(&ctx.clock);
            tasks.push(self.refresh_rolling_hops(target_id));
        }
        Task::batch(tasks)
    }

    fn on_incident(&mut self, record: &ReachabilityEventRecord, ctx: &mut AppCtx) -> Task<Message> {
        self.incidents.append(record);
        if self.context.append(record) {
            self.recompute_path(&ctx.clock);
        }
        self.reload_targets()
    }
}

fn set_series(
    chart: &mut ChartState,
    label: &str,
    points: &[SeriesPoint],
    window: uplink_proto::query::TimeRange,
    clock: &MotionClock,
) {
    let xs = points.iter().map(|p| p.ts_unix_ms).collect();
    let values = points.iter().map(|p| Some(p.value as f32)).collect();
    chart.set_data(
        ChartData::new(xs).with_series(Series::new(label, values)),
        clock,
    );
    chart.set_window(Some(window), clock);
}

fn now_ms_i64() -> UnixMs {
    i64::try_from(now_ms()).unwrap_or(i64::MAX)
}

fn export(table: ExportTable, base: String, format: ExportFormat) -> Task<Message> {
    Task::perform(save_export(table, base, format), Message::Exported)
}

fn failure_toast(ctx: &mut AppCtx, title: &str, failure: &Failure) {
    ctx.toast(
        ToastOptions::new(failure.message())
            .title(title)
            .tone(Tone::Danger),
    );
}

fn escape_pressed(
    event: iced::Event,
    _status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. })
            if modal::is_escape(&key) =>
        {
            Some(Message::Escape)
        }
        _ => None,
    }
}

/// Emits the activity once when the subscription starts and again whenever it flips.
fn activity_changes(activity: &(bool, bool)) -> impl Stream<Item = Message> + use<> {
    let (connected, visible) = *activity;
    stream::once(std::future::ready(Message::Activity { connected, visible }))
        .chain(stream::pending())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::runtime::Runtime;
    use uplink_proto::reachability::{ReachabilityEvent, Target};

    use super::model::runs_history::test_support::{hop, run};
    use super::*;

    fn state() -> (Runtime, AppCtx, State) {
        let runtime = Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let state = State::new(&ctx);
        (runtime, ctx, state)
    }

    fn status(id: &str, run: Option<ProbeRun>) -> TargetStatus {
        TargetStatus {
            target: Target::new(id, "1.1.1.1"),
            state: TargetState::Up,
            consecutive_failures: 0,
            last_run: run,
        }
    }

    fn ip(last: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)))
    }

    fn run_for(id: &str, started: i64, hops: Vec<HopStat>) -> ProbeRun {
        ProbeRun {
            target_id: id.into(),
            ..run(started, 0.0, hops)
        }
    }

    #[test]
    fn the_first_target_is_selected_and_its_last_run_seeds_the_path() {
        let (_rt, mut ctx, mut state) = state();
        let seeded = run_for("a", 1, vec![hop(1, ip(1), 0.0, Some(2.0))]);
        let _ = state.update(
            Message::TargetsLoaded(Ok(vec![status("a", Some(seeded)), status("b", None)])),
            &mut ctx,
        );
        assert_eq!(state.selected.as_deref(), Some("a"));
        assert_eq!(state.hop_rows.len(), 1);
        assert_eq!(state.path_graph.layout().nodes.len(), 2);
        assert_eq!(state.hop_choices.len(), 1);
    }

    #[test]
    fn rolling_hops_replace_the_seed_and_stale_replies_are_dropped() {
        let (_rt, mut ctx, mut state) = state();
        let seeded = run_for("a", 1, vec![hop(1, ip(1), 0.0, Some(2.0))]);
        let _ = state.update(
            Message::TargetsLoaded(Ok(vec![status("a", Some(seeded)), status("b", None)])),
            &mut ctx,
        );
        let rolling = vec![
            hop(1, ip(1), 0.0, Some(2.0)),
            hop(2, ip(2), 60.0, Some(9.0)),
        ];
        let _ = state.update(
            Message::RollingHopsLoaded("b".into(), Ok(rolling.clone())),
            &mut ctx,
        );
        assert_eq!(
            state.hop_rows.len(),
            1,
            "a reply for another target is ignored"
        );
        let _ = state.update(
            Message::RollingHopsLoaded("a".into(), Ok(rolling)),
            &mut ctx,
        );
        assert_eq!(state.hop_rows.len(), 2);
        assert!(state.path_graph.has_danger_edges());
    }

    #[test]
    fn a_blamed_hop_from_the_incident_context_is_highlighted() {
        let (_rt, mut ctx, mut state) = state();
        let seeded = run_for("a", 1, vec![hop(1, ip(1), 0.0, Some(2.0))]);
        let _ = state.update(
            Message::TargetsLoaded(Ok(vec![status("a", Some(seeded))])),
            &mut ctx,
        );
        let record = ReachabilityEventRecord {
            event: ReachabilityEvent::HopFailure {
                target_id: "a".into(),
                hop: uplink_proto::reachability::HopRef {
                    ttl: 1,
                    address: ip(1),
                    enrichment: None,
                },
                consecutive_failures: 3,
                ts_unix_ms: 5,
            },
            summary: "hop 1 failing".into(),
        };
        let _ = state.update(
            Message::ContextLoaded("a".into(), Ok(vec![record])),
            &mut ctx,
        );
        assert!(state.hop_rows[0].blamed);
    }

    #[test]
    fn a_new_target_editor_saves_and_closes() {
        let (_rt, mut ctx, mut state) = state();
        let _ = state.update(Message::AddTarget, &mut ctx);
        let _ = state.update(Message::Editor(TargetEdit::Name("CF".into())), &mut ctx);
        let _ = state.update(
            Message::Editor(TargetEdit::Host("1.1.1.1".into())),
            &mut ctx,
        );
        let _ = state.update(Message::SaveTarget, &mut ctx);
        assert!(state.editor.as_ref().unwrap().saving);
        let _ = state.update(Message::Escape, &mut ctx);
        assert!(state.editor.is_some(), "a saving editor ignores Escape");
        let _ = state.update(Message::TargetSaved(Ok(())), &mut ctx);
        assert!(state.editor.is_none());
    }

    #[test]
    fn a_refused_save_keeps_the_editor_with_the_agent_message() {
        let (_rt, mut ctx, mut state) = state();
        let _ = state.update(Message::AddTarget, &mut ctx);
        let _ = state.update(
            Message::TargetSaved(Err(Failure::rejected(
                "BadRequest",
                "ping_count 500 is out of range 1..=60",
            ))),
            &mut ctx,
        );
        let editor = state.editor.as_ref().expect("stays open");
        assert!(editor.error.is_some());
        assert!(!editor.saving);
    }

    #[test]
    fn a_live_run_updates_the_status_card_and_the_selected_path() {
        let (_rt, mut ctx, mut state) = state();
        let _ = state.update(
            Message::TargetsLoaded(Ok(vec![status("a", None)])),
            &mut ctx,
        );
        assert!(state.hop_rows.is_empty());
        let live = run_for("a", 10, vec![hop(1, ip(1), 0.0, Some(2.0))]);
        let _ = state.on_run(live, &mut ctx);
        assert_eq!(state.hop_rows.len(), 1);
        assert!(state.target("a").unwrap().last_run.is_some());
    }

    #[test]
    fn stale_history_replies_are_dropped() {
        let (_rt, mut ctx, mut state) = state();
        let _ = state.update(
            Message::TargetsLoaded(Ok(vec![status("a", None)])),
            &mut ctx,
        );
        let stale = HistoryQueryKey {
            target_id: "a".into(),
            range: TimeRangePreset::SevenDays,
        };
        let _ = state.update(Message::LatencyLoaded(stale, Ok(vec![])), &mut ctx);
        assert!(matches!(state.latency, Loadable::Idle));
        let current = state.history_key().unwrap();
        let _ = state.update(Message::LatencyLoaded(current, Ok(vec![])), &mut ctx);
        assert!(matches!(state.latency, Loadable::Ready(_)));
    }

    #[test]
    fn a_report_failure_is_shown_next_to_its_row() {
        let (_rt, mut ctx, mut state) = state();
        let key = EventKey {
            kind: uplink_proto::reachability::ReachabilityEventKind::EndpointDown,
            target_id: "a".into(),
            ts_unix_ms: 1,
        };
        state.report_busy = Some((key.clone(), ReportFormat::Pdf));
        let _ = state.update(
            Message::ReportSaved(key.clone(), Err(Failure::NotConnected)),
            &mut ctx,
        );
        assert!(state.report_busy.is_none());
        assert_eq!(
            state.report_errors.get(&key).map(String::as_str),
            Some(Failure::NotConnected.message().as_str())
        );
    }
}
