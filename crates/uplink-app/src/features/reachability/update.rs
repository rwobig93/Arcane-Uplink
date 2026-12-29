//! State transitions: the message handler and the loads, selection and chart refreshes behind it.

use iced::Task;
use uplink_proto::query::SeriesPoint;
use uplink_proto::reachability::TargetStatus;

use super::client::{fetch_and_save_report, Failure};
use super::hop_table::HopRow;
use super::model::export::{incidents_table, targets_table};
use super::model::incident_events::{latest_path_change, ActiveCause};
use super::model::incident_list::{visible_incidents, IncidentFilter};
use super::model::incident_report::report_theme;
use super::model::path_layout::compute_path_layout;
use super::model::runs_history::{
    hop_latency_history_from_runs, hop_loss_history_from_runs, loss_history_from_runs,
};
use super::target_editor::TargetEditor;
use super::{
    HopChoice, Loadable, Message, State, TargetChoice, CONTEXT_RANGE, HISTORY_CHART_WIDTH,
    HISTORY_MAX_POINTS, HISTORY_TAB, INCIDENTS_TAB, PATH_HISTORY_RANGE, PATH_TAB,
};
use crate::format::{ExportFormat, ExportTable};
use crate::kit::chart::{ChartData, ChartState, PointCountOptions, Series};
use crate::kit::export::{save_export, ExportOutcome};
use crate::kit::focus_reveal::scroll_body_to_top;
use crate::kit::toast::ToastOptions;
use crate::motion::MotionClock;
use crate::shell::ctx::AppCtx;
use crate::shell::entity_actions::EntityShell;
use uplink_core::time::now_unix_ms;
use uplink_host::shell_actions::ShellActions;

impl State {
    fn export(&mut self, table: ExportTable, base: String, format: ExportFormat) -> Task<Message> {
        self.exports += 1;
        Task::perform(save_export(table, base, format), Message::Exported)
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Activity { connected, visible } => self.on_activity(connected, visible, ctx),
            Message::Pulse(_) => Task::none(),
            Message::Pillar(event) => self.on_pillar(event, ctx),
            Message::Escape => {
                if self.pending_delete.is_some() && !self.deleting {
                    self.pending_delete = None;
                } else if self.editor.as_ref().is_some_and(|e| !e.is_saving()) {
                    self.editor = None;
                } else if self.pending_delete.is_none()
                    && self.editor.is_none()
                    && self.hop_detail.take().is_none()
                    && self.incident_detail.take().is_none()
                {
                    self.path_history.close();
                }
                Task::none()
            }
            Message::Tab(index) => {
                self.filter.clear();
                self.incident_filter = IncidentFilter::default();
                self.tabs.select(index, &ctx.clock);
                if index == HISTORY_TAB {
                    return self.load_history();
                }
                if self.incident_target.take().is_some() {
                    return self.load_incidents();
                }
                Task::none()
            }
            Message::Filter(query) => {
                self.filter = query;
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
                        return self.refresh_hop_incident();
                    }
                }
                Task::none()
            }
            Message::OpenPathHistory => {
                let Some(target_id) = self.selected.clone() else {
                    return Task::none();
                };
                self.path_history.open(target_id.clone());
                let range = PATH_HISTORY_RANGE.window_ending_at(now_unix_ms());
                let reply_id = target_id.clone();
                Task::perform(
                    self.client.clone().path_changes(target_id, range),
                    move |r| Message::PathHistoryLoaded(reply_id, r),
                )
            }
            Message::ClosePathHistory => {
                self.path_history.close();
                Task::none()
            }
            Message::PathHistoryLoaded(target_id, result) => {
                self.path_history.set_result(&target_id, result);
                Task::none()
            }
            Message::PathHistoryPage(page) => {
                self.path_history.go_to_page(page);
                Task::none()
            }
            Message::TogglePathChange(ts_unix_ms) => {
                self.path_history.toggle(ts_unix_ms);
                Task::none()
            }
            Message::HopTable(message) => self.on_hop_table(message, ctx),
            Message::HopTableKey(key) => self.on_hop_key(key),
            Message::HopMenu(ttl, address, at) => self.on_graph_menu(ttl, address, at, ctx),
            Message::ShowHopHistory(ttl, address) => self.show_hop_history(ttl, address, ctx),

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
                self.export(table, format!("reachability-history-{id}"), format)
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
            Message::ExportIncidents(format) => {
                let table = incidents_table(&visible_incidents(
                    self.incidents.records(),
                    &self.incident_filter,
                ));
                self.export(table, "reachability-incidents".into(), format)
            }
            Message::IncidentTarget(target) => {
                self.incident_target = target;
                self.load_incidents()
            }
            Message::IncidentScopeChanged(scope) => {
                self.incident_filter.set_scope(scope);
                Task::none()
            }
            Message::ToggleIncidentKind(kind) => {
                self.incident_filter.toggle_kind(kind);
                Task::none()
            }
            Message::IncidentMenu(key, trigger) => {
                self.request_incident_menu(key, trigger, ctx);
                Task::none()
            }
            Message::ShowTargetPath(target_id) => {
                let select = self.select(Some(target_id), ctx);
                self.tabs.select(PATH_TAB, &ctx.clock);
                select
            }
            Message::RevealReport(path) => Task::perform(
                ShellActions::reveal_async(path.to_string_lossy().into_owned()),
                Message::Revealed,
            ),
            Message::Revealed(result) => {
                if let Some(toast) = EntityShell::toast_for(&result) {
                    ctx.toast(toast);
                }
                Task::none()
            }
            Message::SaveReport(key, format) => {
                if self.report_busy.is_some() {
                    return Task::none();
                }
                self.report_errors.remove(&key);
                self.report_busy = Some((key.clone(), format));
                let client = self.client.clone();
                // Captured now, so a theme change while the agent renders does not matter.
                let spec = ctx.theme.spec();
                let theme = report_theme(&spec.name, &spec.palette);
                Task::perform(
                    fetch_and_save_report(client, key.clone(), format, theme),
                    move |result| Message::ReportSaved(key, result),
                )
            }
            Message::ReportSaved(key, result) => {
                let format = self.report_busy.take().map(|(_, format)| format);
                self.report_retry.remove(&key);
                match result {
                    Ok(ExportOutcome::Saved(path)) => {
                        self.saved_reports.insert(key, path.clone());
                        ctx.toast(
                            ToastOptions::success(path.display().to_string())
                                .title("Incident report saved"),
                        );
                    }
                    Ok(ExportOutcome::Cancelled) => {}
                    Ok(ExportOutcome::Failed(reason)) => {
                        self.report_retry.extend(format.map(|f| (key.clone(), f)));
                        self.report_errors.insert(key, reason);
                    }
                    Err(failure) => {
                        self.report_retry.extend(format.map(|f| (key.clone(), f)));
                        self.report_errors.insert(key, failure.message());
                    }
                }
                Task::none()
            }

            Message::OpenIncident(key) => self.open_incident(key, ctx),
            Message::CloseIncident => {
                self.incident_detail = None;
                Task::none()
            }
            Message::IncidentLoaded(key, result) => self.on_incident_loaded(key, result),
            Message::IncidentFollowingLoaded(key, result) => {
                if let Some(detail) = &mut self.incident_detail {
                    detail.set_following(&key, result);
                }
                Task::none()
            }
            Message::IncidentAnalysisLoaded(key, result) => {
                if let Some(detail) = &mut self.incident_detail {
                    detail.set_analysis(&key, result);
                }
                Task::none()
            }
            Message::ShowIncidentList => {
                self.incident_detail = None;
                self.tabs.select(INCIDENTS_TAB, &ctx.clock);
                Task::none()
            }
            Message::OpenIncidentHop(target_id, ttl, address) => {
                self.open_incident_hop(target_id, ttl, address, ctx)
            }
            Message::OpenHop(ttl, address) => self.open_hop_from_graph(ttl, address),
            Message::CloseHop => {
                self.hop_detail = None;
                Task::none()
            }
            Message::HopAnalysisLoaded(key, result) => {
                if let Some(detail) = &mut self.hop_detail {
                    detail.set_analysis(&key, result);
                }
                Task::none()
            }
            Message::HopHistoryLoaded(key, result) => {
                if let Some(detail) = &mut self.hop_detail {
                    detail.set_history(&key, result);
                }
                Task::none()
            }
            Message::HopHistoryPage(page) => {
                if let Some(detail) = &mut self.hop_detail {
                    detail.go_to_page(page);
                }
                Task::none()
            }

            Message::ExportTargets(format) => {
                let targets = self.targets.ready().map(Vec::as_slice).unwrap_or_default();
                let table = targets_table(targets);
                self.export(table, "reachability-targets".into(), format)
            }
            Message::Exported(outcome) => {
                self.exports = self.exports.saturating_sub(1);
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
                    None if editor.is_saving() => Task::none(),
                    None => scroll_body_to_top(),
                }
            }
            Message::TargetSaved(result) => {
                let Some(editor) = &mut self.editor else {
                    return Task::none();
                };
                match result {
                    Ok(()) => {
                        let created = editor.is_new();
                        self.editor = None;
                        ctx.toast(ToastOptions::success(if created {
                            "Target added"
                        } else {
                            "Target saved"
                        }));
                        self.reload_targets()
                    }
                    Err(failure) => {
                        ctx.toast_failure("Could not save the target", &failure);
                        editor.on_failed(failure);
                        Task::none()
                    }
                }
            }
            Message::CloseEditor => {
                if self.editor.as_ref().is_some_and(|e| !e.is_saving()) {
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
                            ToastOptions::info("Results appear when the check finishes.")
                                .title("Check started"),
                        );
                    }
                    Err(failure) => {
                        ctx.toast_failure("Could not start the check", &failure);
                    }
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
                        ctx.toast(ToastOptions::success(format!("Deleted {name}")));
                        self.reload_targets()
                    }
                    Err(failure) => {
                        ctx.toast_failure("Could not delete the target", &failure);
                        Task::none()
                    }
                }
            }
        }
    }

    pub(super) fn reload_all(&mut self) -> Task<Message> {
        let mut tasks = vec![
            Task::perform(
                self.client.clone().capabilities(),
                Message::CapabilitiesLoaded,
            ),
            self.reload_targets(),
            self.load_incidents(),
            self.retry_incident(),
        ];
        if let Some(id) = self.selected.clone() {
            tasks.push(self.load_path(id));
            if self.tabs.selected() == HISTORY_TAB {
                tasks.push(self.load_history());
            }
        }
        Task::batch(tasks)
    }

    pub(super) fn reload_targets(&mut self) -> Task<Message> {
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

    pub(super) fn on_targets(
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
                let state_before = self.selected_target().map(|s| s.state);
                self.targets = Loadable::Ready(targets);
                match keep {
                    Some(_) => {
                        // A first run can arrive through a reload rather than the live topic.
                        let first_run = self.latest_run.is_none();
                        if first_run {
                            self.latest_run =
                                self.selected_target().and_then(|s| s.last_run.clone());
                        }
                        // The likely cause follows the target state, which only a reload carries.
                        let state_changed = self.selected_target().map(|s| s.state) != state_before;
                        if state_changed || (first_run && self.latest_run.is_some()) {
                            self.recompute_path(&ctx.clock);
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
                    && !failure.is_denied() =>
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

    /// Switches the target the path and history views follow.
    pub(super) fn select(&mut self, id: Option<String>, ctx: &mut AppCtx) -> Task<Message> {
        if id == self.selected {
            return Task::none();
        }
        self.selected = id.clone();
        self.latest_run = self.selected_target().and_then(|s| s.last_run.clone());
        self.rolling_hops = Loadable::Idle;
        self.context.reset(id.clone());
        self.path_history.close();
        self.hop_detail = None;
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

    pub(super) fn load_path(&mut self, target_id: String) -> Task<Message> {
        if matches!(self.rolling_hops, Loadable::Idle) {
            self.rolling_hops = Loadable::Loading;
        }
        let now = now_unix_ms();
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

    pub(super) fn refresh_rolling_hops(&self, target_id: String) -> Task<Message> {
        let id = target_id.clone();
        Task::perform(self.client.clone().rolling_hops(target_id), move |r| {
            Message::RollingHopsLoaded(id, r)
        })
    }

    pub(super) fn recompute_path(&mut self, clock: &MotionClock) {
        let Some(target_id) = self.selected.clone() else {
            self.hop_rows.clear();
            self.hop_table.apply(&self.hop_rows, &self.hop_columns);
            self.path_graph.clear();
            return;
        };
        let records = self.context.records();
        let blamed = self
            .selected_target()
            .and_then(|status| {
                ActiveCause::resolve(records, &target_id, status.state, self.latest_run.as_ref())
            })
            .cloned();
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

    pub(super) fn load_history(&mut self) -> Task<Message> {
        let Some(key) = self.history_key() else {
            return Task::none();
        };
        let window = key.range.window_ending_at(now_unix_ms());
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
    pub(super) fn refresh_hop_choices(&mut self) {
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

    pub(super) fn refresh_history_charts(&mut self, clock: &MotionClock) {
        let window = self.history_range.window_ending_at(now_unix_ms());
        let empty: &[SeriesPoint] = &[];
        let latency = self.latency.ready().map_or(empty, Vec::as_slice);
        set_series(
            &mut self.latency_chart,
            "Round-trip time (ms)",
            latency,
            window,
            clock,
        );
        set_series(
            &mut self.loss_chart,
            "Packet loss (%)",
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
            "Round-trip time (ms)",
            &hop_latency,
            window,
            clock,
        );
        set_series(
            &mut self.hop_loss_chart,
            "Packet loss (%)",
            &hop_loss,
            window,
            clock,
        );
    }

    pub(super) fn load_incidents(&mut self) -> Task<Message> {
        self.incidents.reset(self.incident_target.clone());
        self.incidents_status = Loadable::Loading;
        let range = self.incidents_range;
        Task::perform(
            self.client.clone().events(
                self.incident_target.clone(),
                range.window_ending_at(now_unix_ms()),
            ),
            move |r| Message::IncidentsLoaded(range, r),
        )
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
