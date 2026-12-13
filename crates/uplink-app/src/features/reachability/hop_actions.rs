//! What clicking, activating or right-clicking a hop does: selection shared by the graph and the
//! hop table, the hop dialog, the context menu and the history shortcut.

use std::net::IpAddr;

use iced::{Point, Task};
use uplink_proto::reachability::HopStat;

use super::{HopChoice, Message, State, HISTORY_TAB, PATH_TAB};
use crate::kit::context_area::ContextTrigger;
use crate::kit::table::{Outcome, TableKey, TableMessage};
use crate::shell::ctx::AppCtx;
use crate::shell::entity_menu::{EntityMenuRequest, EntityRef};

impl State {
    /// The hop table takes arrow keys and Enter while it is on screen and no dialog or editor is open.
    pub(super) fn hop_table_has_keyboard(&self) -> bool {
        self.tabs.selected() == PATH_TAB
            && !self.hop_rows.is_empty()
            && self.hop_detail.is_none()
            && self.incident_detail.is_none()
            && !self.path_history.is_open()
            && self.editor.is_none()
            && self.pending_delete.is_none()
    }

    /// The hop number of the selected table row, which the graph draws a ring around.
    pub(super) fn selected_hop_ttl(&self) -> Option<u8> {
        self.hop_table
            .selected()
            .and_then(|row| self.hop_rows.get(row))
            .map(|row| row.ttl)
    }

    /// Selects the table row of `ttl` so the table and the graph show the same hop.
    pub(super) fn select_hop_row(&mut self, ttl: u8) {
        let row = self.hop_rows.iter().position(|r| r.ttl == ttl);
        self.hop_table.select(row);
        if let Some(position) =
            row.and_then(|r| self.hop_table.order().iter().position(|&i| i == r))
        {
            self.hop_table.scroll_to_position(position);
        }
    }

    pub(super) fn on_hop_table(
        &mut self,
        message: TableMessage,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let context = match &message {
            TableMessage::Context { row, trigger } => Some((*row, *trigger)),
            _ => None,
        };
        let outcome = self
            .hop_table
            .update(message, &self.hop_rows, &self.hop_columns);
        if let Some((row, trigger)) = context {
            if let Some(ttl) = self.hop_rows.get(row).map(|r| r.ttl) {
                self.request_hop_menu(ttl, None, trigger, ctx);
            }
        }
        self.on_hop_outcome(outcome)
    }

    pub(super) fn on_hop_key(&mut self, key: TableKey) -> Task<Message> {
        let outcome = self.hop_table.navigate(key);
        let scroll = self.hop_table.scroll_task();
        Task::batch([self.on_hop_outcome(outcome), scroll])
    }

    /// Enter or a double click on a row opens the hop dialog.
    fn on_hop_outcome(&mut self, outcome: Outcome) -> Task<Message> {
        let Outcome::Activated(row) = outcome else {
            return Task::none();
        };
        let Some(ttl) = self.hop_rows.get(row).map(|r| r.ttl) else {
            return Task::none();
        };
        let address = self.hop_stat(ttl, None).and_then(|h| h.address);
        self.open_hop(ttl, address)
    }

    /// A click on a graph node selects its row and opens the hop dialog.
    pub(super) fn open_hop_from_graph(
        &mut self,
        ttl: u8,
        address: Option<IpAddr>,
    ) -> Task<Message> {
        self.select_hop_row(ttl);
        self.open_hop(ttl, address)
    }

    /// A right press on a graph node selects its row and opens the hop menu there.
    pub(super) fn on_graph_menu(
        &mut self,
        ttl: u8,
        address: Option<IpAddr>,
        at: Point,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        self.select_hop_row(ttl);
        self.request_hop_menu(ttl, address, ContextTrigger::Pointer(at), ctx);
        Task::none()
    }

    /// Opens the history charts narrowed to one hop, when the current path has it.
    pub(super) fn show_hop_history(
        &mut self,
        ttl: u8,
        address: Option<IpAddr>,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let choice = self
            .hop_choices
            .iter()
            .copied()
            .find(|c| c.ttl == ttl && (address.is_none() || c.address == address))
            .or_else(|| {
                self.hop_stat(ttl, address).map(|h| HopChoice {
                    ttl: h.ttl,
                    address: h.address,
                })
            });
        self.history_hop = choice;
        self.tabs.select(HISTORY_TAB, &ctx.clock);
        let load = self.load_history();
        self.refresh_history_charts(&ctx.clock);
        load
    }

    /// The displayed hop `ttl`; `address` narrows it when several hops answered at that distance.
    fn hop_stat(&self, ttl: u8, address: Option<IpAddr>) -> Option<&HopStat> {
        self.displayed_hops()
            .iter()
            .find(|h| h.ttl == ttl && (address.is_none() || h.address == address))
    }

    fn request_hop_menu(
        &self,
        ttl: u8,
        address: Option<IpAddr>,
        trigger: ContextTrigger,
        ctx: &mut AppCtx,
    ) {
        let hop = self.hop_stat(ttl, address);
        let entity = EntityRef::Hop {
            ttl,
            address: address.or_else(|| hop.and_then(|h| h.address)),
            host: hop
                .and_then(|h| h.enrichment.as_ref())
                .and_then(|e| e.rdns.clone()),
        };
        ctx.request_entity_menu(EntityMenuRequest::new(entity, trigger));
    }
}
