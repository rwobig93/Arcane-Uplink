//! A fixed-height table with a keyed selection that survives row replacement.

use iced::widget::container;
use iced::{Element, Length, Task};

use super::Message;
use crate::kit::empty_state::EmptyState;
use crate::kit::table::{
    table, Column, Outcome, RowMetrics, SortDirection, TableKey, TableMessage, TableState,
};
use crate::theme::Palette;

pub struct Grid<R, M = Message> {
    state: TableState,
    rows: Vec<R>,
    columns: Vec<Column<R, M>>,
    key: for<'a> fn(&'a R) -> &'a str,
    wrap: fn(TableMessage) -> M,
    selected: Option<String>,
    height: f32,
    empty: &'static str,
}

impl<R, M: Clone + Send + 'static> Grid<R, M> {
    pub fn new(
        columns: Vec<Column<R, M>>,
        key: for<'a> fn(&'a R) -> &'a str,
        wrap: fn(TableMessage) -> M,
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

    /// Makes rows publish `TableMessage::Context` on a right press or the menu key.
    pub fn with_row_context(mut self) -> Self {
        self.state.set_row_context(true);
        self
    }

    /// The row a table message refers to; message indices are positions in the rows last set,
    /// not in the sorted order.
    pub fn row(&self, index: usize) -> Option<&R> {
        self.rows.get(index)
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

    /// Sorts by column `id` and reorders the rows already present.
    pub fn sort_by(&mut self, id: &'static str, direction: SortDirection) {
        self.state.set_sort(Some((id, direction)));
        self.state.apply(&self.rows, &self.columns);
    }

    /// Swaps the column set; the sort and selection stay while their column still exists.
    pub fn set_columns(&mut self, columns: Vec<Column<R, M>>) {
        self.columns = columns;
        self.state.apply(&self.rows, &self.columns);
    }

    /// Selects the row with `key` and scrolls it into view; clears the selection when absent.
    pub fn select_key(&mut self, key: &str) -> Task<M> {
        let find = self.key;
        let Some(row) = self.rows.iter().position(|row| find(row) == key) else {
            self.clear_selection();
            return Task::none();
        };
        self.selected = Some(key.to_owned());
        self.state.select(Some(row));
        if let Some(position) = self.state.order().iter().position(|&i| i == row) {
            self.state.scroll_to_position(position);
        }
        self.state.scroll_task()
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
        self.state.select(None);
    }

    pub fn update(&mut self, message: TableMessage) -> Task<M> {
        let outcome = self.state.update(message, &self.rows, &self.columns);
        self.apply_outcome(outcome)
    }

    pub fn navigate(&mut self, key: TableKey) -> Task<M> {
        let outcome = self.state.navigate(key);
        self.apply_outcome(outcome)
    }

    fn apply_outcome(&mut self, outcome: Outcome) -> Task<M> {
        if let Outcome::Selected(row) | Outcome::Activated(row) = outcome {
            let key = self.key;
            self.selected = self.rows.get(row).map(|r| key(r).to_owned());
        }
        self.state.scroll_task()
    }

    pub fn view<'a>(&'a self, palette: Palette) -> Element<'a, M>
    where
        M: 'a,
    {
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

impl<R, M> std::fmt::Debug for Grid<R, M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grid")
            .field("rows", &self.rows.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}
