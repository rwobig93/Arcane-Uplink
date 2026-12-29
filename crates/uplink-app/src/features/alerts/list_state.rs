//! Selection, paging, detail and bulk-action helpers of the alerts screen state.

use super::*;

impl State {
    /// The alert list the selected tab shows, or `None` on the other tabs.
    pub(super) fn alert_list(&self) -> Option<AlertList> {
        match self.tabs.selected() {
            ACTIVE_TAB => Some(AlertList::Active),
            HISTORY_TAB => Some(AlertList::History),
            _ => None,
        }
    }

    pub(super) fn list(&self, list: AlertList) -> &ListState {
        match list {
            AlertList::Active => &self.active,
            AlertList::History => &self.history,
        }
    }

    pub(super) fn list_mut(&mut self, list: AlertList) -> &mut ListState {
        match list {
            AlertList::Active => &mut self.active,
            AlertList::History => &mut self.history,
        }
    }

    /// What the agent is asked for to fill `list`: Active is the firing, unacknowledged alerts (snoozed included), History all.
    pub(super) fn list_filter(&self, list: AlertList) -> AlertFilter {
        let text = self.filter.trim();
        AlertFilter {
            state: (list == AlertList::Active).then_some(AlertState::Firing),
            unacknowledged_only: list == AlertList::Active,
            text: (!text.is_empty()).then(|| text.to_owned()),
        }
    }

    pub(super) fn page_query(&self, list: AlertList) -> PageQuery {
        PageQuery {
            filter: self.list_filter(list),
            offset: u32::try_from(self.list(list).pager.offset()).unwrap_or(u32::MAX),
        }
    }

    /// Whether the current page has rows and every one is ticked.
    pub(super) fn all_page_selected(&self) -> bool {
        let rows = &self.active.records;
        !rows.is_empty() && rows.iter().all(|r| self.selection.contains(r.id))
    }

    /// How many alerts the selection covers.
    pub(super) fn selection_count(&self) -> usize {
        self.selection.count(self.active.pager.total())
    }

    pub(super) fn selection_banner(&self) -> Option<Banner> {
        Banner::of(
            &self.selection,
            self.all_page_selected(),
            self.active.records.len(),
            self.active.pager.total(),
        )
    }

    /// The selection as a bulk target.
    pub(super) fn selection_target(&self) -> Option<BulkTarget> {
        if let Some(filter) = self.selection.all_matching() {
            return Some(BulkTarget::Matching(filter.clone()));
        }
        let ids: Vec<i64> = self.selection.ids().iter().copied().collect();
        (!ids.is_empty()).then_some(BulkTarget::Ids(ids))
    }

    /// Whether the Snooze button cancels instead: every selected alert is a snoozed one on the
    /// current page.
    pub(super) fn selection_is_snoozed(&self, now: i64) -> bool {
        let ids = self.selection.ids();
        self.selection.all_matching().is_none()
            && !ids.is_empty()
            && ids.iter().all(|id| {
                self.active
                    .records
                    .iter()
                    .any(|r| r.id == *id && is_alert_snoozed(r, now))
            })
    }

    /// The snooze to run on confirm, or `None` while the dialog is closed or its draft invalid.
    pub(super) fn snooze_request(&self, now: i64) -> Option<(BulkOp, BulkTarget)> {
        let draft = self.snooze_dialog.as_ref()?;
        let until_unix_ms = draft
            .until_unix_ms(&self.snooze_presets, SNOOZE_MAX_DAYS, now)
            .ok()?;
        Some((BulkOp::Snooze { until_unix_ms }, self.snooze_target()?))
    }

    /// The alerts the snooze dialog applies to.
    pub(super) fn snooze_target(&self) -> Option<BulkTarget> {
        match self.snooze_for {
            Some(id) => self
                .active
                .records
                .iter()
                .any(|record| record.id == id)
                .then(|| BulkTarget::Ids(vec![id])),
            None => self.selection_target(),
        }
    }

    /// How many alerts the snooze dialog applies to.
    pub(super) fn snooze_count(&self) -> usize {
        match self.snooze_for {
            Some(_) => 1,
            None => self.selection_count(),
        }
    }

    /// The record open in the detail dialog, looked up again in the list it came from.
    pub(super) fn detail_record(&self) -> Option<&AlertRecord> {
        let (id, origin) = self.detail?;
        let records = match origin {
            DetailOrigin::Active => &self.active.records,
            DetailOrigin::History => &self.history.records,
        };
        records.iter().find(|record| record.id == id)
    }

    pub(super) fn detail_model(&self, now: i64) -> Option<DetailModel> {
        let (_, origin) = self.detail?;
        Some(match self.detail_record() {
            Some(record) => {
                DetailModel::from_record(record, origin, &self.rules, &self.lookups, now)
            }
            None => DetailModel::unavailable(),
        })
    }

    /// The detail alert's id while the dialog offers actions on it.
    pub(super) fn detail_actionable(&self) -> Option<i64> {
        let (id, _) = self.detail?;
        self.detail_model(now_unix_ms())?.actions.map(|_| id)
    }

    /// Whether a bulk run is in flight.
    pub(super) fn busy(&self) -> bool {
        self.bulk.is_some()
    }

    /// Runs `op` on the detail alert without disturbing the ticked rows.
    pub(super) fn start_detail_run(&mut self, op: BulkOp, id: i64) -> Task<Message> {
        if self.busy() {
            return Task::none();
        }
        let task = self.start_bulk(op, BulkTarget::Ids(vec![id]));
        self.keep_selection = self.busy();
        task
    }

    pub(super) fn start_bulk(&mut self, op: BulkOp, target: BulkTarget) -> Task<Message> {
        if self.busy() {
            return Task::none();
        }
        let (total, matching) = match &target {
            BulkTarget::Ids(ids) => (ids.len(), false),
            BulkTarget::Matching(_) => (self.active.pager.total(), true),
        };
        if total == 0 {
            return Task::none();
        }
        self.confirming = false;
        self.bulk = Some(BulkProgress {
            op,
            total,
            matching,
        });
        let client = self.client.clone();
        let queries = self.queries();
        Task::perform(
            async move {
                let outcome = client.clone().bulk(target, op).await;
                let reloaded = load_alerts(client, queries).await;
                (outcome, reloaded)
            },
            move |(outcome, reloaded)| Message::BulkFinished {
                op,
                total,
                outcome,
                reloaded,
            },
        )
    }

    pub(super) fn queries(&self) -> [PageQuery; 2] {
        [
            self.page_query(AlertList::Active),
            self.page_query(AlertList::History),
        ]
    }

    /// Takes a reload's pages, skipping any whose request no longer matches the lists, and
    /// reloads when a page was skipped or the last page emptied out and the pager stepped back.
    pub(super) fn apply_loaded(&mut self, result: LoadedAlerts, ctx: &mut AppCtx) -> Task<Message> {
        match result {
            Ok(reply) => {
                let mut reload = false;
                for (list, paged) in [
                    (AlertList::Active, reply.active),
                    (AlertList::History, reply.history),
                ] {
                    if paged.query != self.page_query(list) {
                        reload = true;
                        continue;
                    }
                    reload |= self.accept_page(list, paged.page);
                }
                if reload {
                    return self.reload_alerts();
                }
            }
            Err(
                failure
                @ (Failure::Failed(_) | Failure::Rejected { .. } | Failure::UnexpectedReply),
            ) => {
                ctx.toast_failure("Could not load alerts", &failure);
            }
            Err(_) => {}
        }
        Task::none()
    }

    /// Stores a page; returns whether the pager had to step back to an earlier page.
    pub(super) fn accept_page(&mut self, list: AlertList, page: AlertPage) -> bool {
        // Without a text filter the Active total is the unacknowledged firing count; with one
        // the agent's unfiltered count would include acknowledged alerts, so the tab keeps its label.
        let unfiltered_by_text = list == AlertList::Active && self.filter.trim().is_empty();
        let unfiltered = if unfiltered_by_text {
            page.total
        } else {
            page.unfiltered_total
        };
        let target = self.list_mut(list);
        let before = target.pager.page();
        target.pager.set_total(page.total as usize);
        target.unfiltered = unfiltered as usize;
        target.records = page.records;
        let clamped = target.pager.page() != before;
        if unfiltered_by_text {
            self.tab_items[ACTIVE_TAB] = TabItem::new(format!("Active ({})", page.total));
        }
        if clamped {
            self.selection.clear_matching();
        }
        clamped
    }

    /// The result changed shape (filter, switch or tab): back to the first page, selection gone.
    pub(super) fn restart_lists(&mut self) -> Task<Message> {
        self.active.pager.reset();
        self.history.pager.reset();
        self.selection.clear();
        self.confirming = false;
        self.reload_alerts()
    }

    /// Moves a list to `page` and loads it; a different page ends an all-matching selection.
    pub(super) fn go_to_page(&mut self, list: AlertList, page: usize) -> Task<Message> {
        let target = self.list_mut(list);
        let before = target.pager.page();
        target.pager.go_to(page);
        if target.pager.page() == before {
            return Task::none();
        }
        self.selection.clear_matching();
        self.confirming = false;
        self.reload_alerts()
    }

    pub(super) fn on_bulk_finished(
        &mut self,
        op: BulkOp,
        total: usize,
        outcome: BulkOutcome,
        reloaded: LoadedAlerts,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let reload = self.apply_loaded(reloaded, ctx);
        if !std::mem::take(&mut self.keep_selection) {
            self.selection.clear();
        }
        // A filter-based run does not know its size upfront, so it reports what the agent did.
        let matching = self.bulk.is_some_and(|progress| progress.matching);
        let seen = outcome.done + outcome.failed.len();
        let total = if matching && seen > 0 { seen } else { total };
        self.bulk = None;
        let summary = bulk_summary(op, outcome.done, total);
        match outcome.first_failure() {
            None => {
                ctx.toast(ToastOptions::success(summary));
            }
            Some(first) => {
                ctx.toast_failure(&summary, first);
            }
        }
        reload
    }

    pub(super) fn acknowledge(&mut self, confirmed: bool) -> Task<Message> {
        if self.busy() {
            return Task::none();
        }
        let Some(target) = self.selection_target() else {
            return Task::none();
        };
        let wide = matches!(target, BulkTarget::Matching(_))
            && self.active.pager.total() > MATCHING_CONFIRM_ABOVE;
        if wide && !confirmed {
            self.confirming = true;
            return Task::none();
        }
        self.start_bulk(BulkOp::Acknowledge, target)
    }
}
