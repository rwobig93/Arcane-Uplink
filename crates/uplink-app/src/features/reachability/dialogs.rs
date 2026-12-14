//! Opening and loading the incident and hop dialogs.

use std::net::IpAddr;

use iced::Task;
use uplink_core::time::now_unix_ms;
use uplink_proto::query::TimeRange;
use uplink_proto::reachability::{ReachabilityEventKind, ReachabilityEventRecord};

use super::client::Failure;
use super::model::hop_detail::{ActiveIncident, HopDetail, HopKey};
use super::model::incident_detail::{IncidentDetail, IncidentLink};
use super::model::incident_events::{blamed_hop_of, ActiveCause, EventKey};
use super::model::incident_list::visible_incidents;
use super::{Loadable, Message, State, INCIDENTS_TAB, PATH_HISTORY_RANGE, PATH_TAB};
use crate::kit::context_area::ContextTrigger;
use crate::shell::ctx::AppCtx;
use crate::shell::entity_menu::{EntityMenuRequest, EntityRef};
use crate::shell::selection::{position_of_name, Progress, Selection as DeepSelection};

impl State {
    /// The configured name of a target, or its id once the target is removed.
    pub(super) fn target_name(&self, target_id: &str) -> String {
        self.target_choices
            .iter()
            .find(|c| c.id == target_id)
            .map_or_else(|| target_id.to_owned(), |c| c.name.clone())
    }

    pub(super) fn has_target(&self, target_id: &str) -> bool {
        self.target_choices.iter().any(|c| c.id == target_id)
    }

    /// Opens the incident dialog on the Incidents tab, from the loaded feed when it holds the
    /// incident and otherwise by fetching exactly that incident.
    pub(super) fn open_incident(&mut self, key: IncidentLink, ctx: &mut AppCtx) -> Task<Message> {
        self.hop_detail = None;
        self.filter.clear();
        self.tabs.select(INCIDENTS_TAB, &ctx.clock);
        let records = self.incidents.records();
        let hit = records.iter().find(|r| EventKey::of(r) == key).cloned();
        let Some(record) = hit else {
            self.incident_detail = Some(IncidentDetail::loading(key.clone()));
            return self.fetch_incident(key);
        };
        let following = records
            .iter()
            .filter(|r| r.event.target_id() == key.target_id)
            .cloned()
            .collect();
        self.incident_detail = Some(IncidentDetail::found(key, record, following));
        self.load_incident_analysis()
    }

    /// Applies a deep link's selection to the tab that is showing. Path & hops:
    /// `target=<name>` picks the target and `hop=<ttl>` then opens that hop. Incidents:
    /// `open=first` opens the first incident listed.
    pub fn apply_selection(
        &mut self,
        selection: &DeepSelection,
        ctx: &mut AppCtx,
    ) -> Progress<Message> {
        match self.tabs.selected() {
            PATH_TAB => self.select_in_path(selection, ctx),
            INCIDENTS_TAB => self.select_incident(selection, ctx),
            _ => Progress::done(Task::none()),
        }
    }

    fn select_in_path(&mut self, selection: &DeepSelection, ctx: &mut AppCtx) -> Progress<Message> {
        let Some(name) = selection.get("target") else {
            return Progress::done(Task::none());
        };
        if self.target_choices.is_empty() {
            return Progress::waiting();
        }
        let Some(id) = position_of_name(self.target_choices.iter().map(|c| c.name.as_str()), name)
            .map(|index| self.target_choices[index].id.clone())
        else {
            tracing::info!(target = name, "a deep link names no reachability target");
            return Progress::done(Task::none());
        };
        let select = self.select(Some(id), ctx);
        let Some(hop) = selection.get("hop") else {
            return Progress::done(select);
        };
        let Ok(ttl) = hop.parse::<u8>() else {
            tracing::info!(hop, "a deep link names a hop that is not a number");
            return Progress::done(select);
        };
        if matches!(self.rolling_hops, Loadable::Idle | Loadable::Loading) {
            return Progress::step(select);
        }
        let Some(address) = self
            .displayed_hops()
            .iter()
            .find(|h| h.ttl == ttl)
            .map(|h| h.address)
        else {
            tracing::info!(ttl, "a deep link names a hop the path does not have");
            return Progress::done(select);
        };
        Progress::done(Task::batch([
            select,
            self.open_hop_from_graph(ttl, address),
        ]))
    }

    fn select_incident(
        &mut self,
        selection: &DeepSelection,
        ctx: &mut AppCtx,
    ) -> Progress<Message> {
        if !selection.wants_first("open") {
            return Progress::done(Task::none());
        }
        if self.incidents_status.ready().is_none() {
            return Progress::waiting();
        }
        let first = visible_incidents(self.incidents.records(), &self.incident_filter)
            .first()
            .map(|row| row.key.clone());
        match first {
            Some(key) => Progress::done(self.open_incident(key, ctx)),
            None => {
                tracing::info!("a deep link opens the first incident but none is listed");
                Progress::done(Task::none())
            }
        }
    }

    /// Fetches one incident through a window of exactly its millisecond.
    fn fetch_incident(&self, key: IncidentLink) -> Task<Message> {
        let range = TimeRange::new(key.ts_unix_ms, key.ts_unix_ms.saturating_add(1));
        Task::perform(
            self.client
                .clone()
                .events(Some(key.target_id.clone()), range),
            move |r| Message::IncidentLoaded(key, r),
        )
    }

    /// Fetches what the target recorded from the incident on, to find how an outage ended.
    fn fetch_following(&self, key: IncidentLink) -> Task<Message> {
        let end = now_unix_ms().max(key.ts_unix_ms).saturating_add(1);
        let range = TimeRange::new(key.ts_unix_ms, end);
        Task::perform(
            self.client
                .clone()
                .events(Some(key.target_id.clone()), range),
            move |r| Message::IncidentFollowingLoaded(key, r),
        )
    }

    pub(super) fn on_incident_loaded(
        &mut self,
        key: IncidentLink,
        result: Result<Vec<ReachabilityEventRecord>, Failure>,
    ) -> Task<Message> {
        let Some(detail) = &mut self.incident_detail else {
            return Task::none();
        };
        detail.set_record(&key, result);
        if detail.key() != &key || detail.found_record().is_none() {
            return Task::none();
        }
        let mut tasks = vec![self.load_incident_analysis()];
        if key.kind == ReachabilityEventKind::EndpointDown {
            tasks.push(self.fetch_following(key));
        }
        Task::batch(tasks)
    }

    /// Requests the evidence of the open incident when its kind records any.
    fn load_incident_analysis(&mut self) -> Task<Message> {
        let Some(detail) = &mut self.incident_detail else {
            return Task::none();
        };
        if !detail.wants_analysis() {
            return Task::none();
        }
        detail.start_analysis();
        let key = detail.key().clone();
        Task::perform(self.client.clone().analysis(key.clone()), move |r| {
            Message::IncidentAnalysisLoaded(key, r)
        })
    }

    /// Asks again for an incident whose first fetch could not reach the agent.
    pub(super) fn retry_incident(&mut self) -> Task<Message> {
        let Some(detail) = &self.incident_detail else {
            return Task::none();
        };
        if detail.record().problem().is_none() {
            return Task::none();
        }
        let key = detail.key().clone();
        self.incident_detail = Some(IncidentDetail::loading(key.clone()));
        self.fetch_incident(key)
    }

    /// Switches to the target's path and opens the dialog for the hop its incident blames.
    pub(super) fn open_incident_hop(
        &mut self,
        target_id: String,
        ttl: u8,
        address: Option<IpAddr>,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        if !self.target_choices.iter().any(|c| c.id == target_id) {
            return Task::none();
        }
        self.incident_detail = None;
        let select = self.select(Some(target_id), ctx);
        Task::batch([select, self.open_hop(ttl, address)])
    }

    /// The incident the selected target is in right now and the hop it blames.
    fn active_incident(&self) -> Option<ActiveIncident> {
        let status = self.selected_target()?;
        let record = ActiveCause::resolve_record(
            self.context.records(),
            &status.target.id,
            status.state,
            self.latest_run.as_ref(),
        )?;
        Some(ActiveIncident {
            key: EventKey::of(record),
            cause: blamed_hop_of(&record.event).cloned(),
        })
    }

    /// Opens the dialog for one hop of the selected target's path.
    pub(super) fn open_hop(&mut self, ttl: u8, address: Option<IpAddr>) -> Task<Message> {
        let Some(target_id) = self.selected.clone() else {
            return Task::none();
        };
        self.incident_detail = None;
        let key = HopKey {
            target_id,
            ttl,
            address,
        };
        let path = self.displayed_hops().to_vec();
        let detail = HopDetail::new(key.clone(), path, self.active_incident());
        let analysis = detail.analysis().is_loading();
        let incident = detail.incident().map(|i| i.key.clone());
        self.hop_detail = Some(detail);
        let range = PATH_HISTORY_RANGE.window_ending_at(now_unix_ms());
        let history_key = key.clone();
        let mut tasks = vec![Task::perform(
            self.client.clone().blame_history(key.identity(), range),
            move |r| Message::HopHistoryLoaded(history_key, r),
        )];
        if let Some(incident) = incident.filter(|_| analysis) {
            tasks.push(Task::perform(
                self.client.clone().analysis(incident),
                move |r| Message::HopAnalysisLoaded(key, r),
            ));
        }
        Task::batch(tasks)
    }

    /// Adopts the target's incident into an open hop dialog that opened before the target's
    /// records arrived.
    pub(super) fn refresh_hop_incident(&mut self) -> Task<Message> {
        let incident = self.active_incident();
        let Some(detail) = &mut self.hop_detail else {
            return Task::none();
        };
        let Some(incident) = incident.filter(|_| detail.incident().is_none()) else {
            return Task::none();
        };
        let key = detail.key().clone();
        if key.target_id != incident.key.target_id {
            return Task::none();
        }
        let evidence = incident.key.clone();
        if !detail.adopt_incident(incident) {
            return Task::none();
        }
        Task::perform(self.client.clone().analysis(evidence), move |r| {
            Message::HopAnalysisLoaded(key, r)
        })
    }
}

impl State {
    /// Opens the context menu of one incident row of the Incidents tab.
    pub(super) fn request_incident_menu(
        &self,
        key: IncidentLink,
        trigger: ContextTrigger,
        ctx: &mut AppCtx,
    ) {
        let summary = self
            .incidents
            .records()
            .iter()
            .find(|record| EventKey::of(record) == key)
            .map(|record| record.summary.clone())
            .unwrap_or_default();
        let entity = EntityRef::Incident {
            target: self.target_name(&key.target_id),
            link: key,
            summary,
        };
        ctx.request_entity_menu(EntityMenuRequest::new(entity, trigger));
    }
}
