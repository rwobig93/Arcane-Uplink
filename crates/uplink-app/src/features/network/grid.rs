//! A fixed-height table with a keyed selection that survives row replacement.

use iced::widget::container;
use iced::{Element, Length, Task};

use super::Message;
use crate::kit::empty_state::EmptyState;
use crate::kit::table::{table, Column, Outcome, RowMetrics, TableKey, TableMessage, TableState};
use crate::theme::Palette;

pub struct Grid<R> {
    state: TableState,
    rows: Vec<R>,
    columns: Vec<Column<R, Message>>,
    key: for<'a> fn(&'a R) -> &'a str,
    wrap: fn(TableMessage) -> Message,
    selected: Option<String>,
    height: f32,
    empty: &'static str,
}

impl<R> Grid<R> {
    pub fn new(
        columns: Vec<Column<R, Message>>,
        key: for<'a> fn(&'a R) -> &'a str,
        wrap: fn(TableMessage) -> Message,
        height: f32,
        empty: &'static str,
    ) -> Self {
        Self {
            state: TableState::new(RowMetrics::default()),
            rows: Vec::new(),
            columns,
            key,
            wrap,
            selected: None,
            height,
            empty,
        }
    }

    /// Replaces the rows, keeping the selected row selected when it is still present.
    pub fn set_rows(&mut self, rows: Vec<R>) {
        self.rows = rows;
        self.state.apply(&self.rows, &self.columns);
        let key = self.key;
        let position = self
            .selected
            .as_deref()
            .and_then(|selected| self.rows.iter().position(|row| key(row) == selected));
        self.state.select(position);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Key of the row the user picked, even while it is momentarily absent from the data.
    pub fn selected_key(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub fn selected_row(&self) -> Option<&R> {
        let key = self.key;
        let selected = self.selected.as_deref()?;
        self.rows.iter().find(|row| key(row) == selected)
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
        self.state.select(None);
    }

    pub fn update(&mut self, message: TableMessage) -> Task<Message> {
        let outcome = self.state.update(message, &self.rows, &self.columns);
        self.apply_outcome(outcome)
    }

    pub fn navigate(&mut self, key: TableKey) -> Task<Message> {
        let outcome = self.state.navigate(key);
        self.apply_outcome(outcome)
    }

    fn apply_outcome(&mut self, outcome: Outcome) -> Task<Message> {
        if let Outcome::Selected(row) | Outcome::Activated(row) = outcome {
            let key = self.key;
            self.selected = self.rows.get(row).map(|r| key(r).to_owned());
        }
        self.state.scroll_task()
    }

    pub fn view<'a>(&'a self, palette: Palette) -> Element<'a, Message> {
        if self.rows.is_empty() {
            return EmptyState::new(self.empty).view(palette);
        }
        container(table(
            &self.state,
            &self.rows,
            &self.columns,
            palette,
            None,
            self.wrap,
        ))
        .width(Length::Fill)
        .height(self.height)
        .into()
    }
}

impl<R> std::fmt::Debug for Grid<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grid")
            .field("rows", &self.rows.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}
