//! Virtualised, sortable table with sticky header, optional column resize, selection, keyboard
//! navigation and flattened tree rows.
//!
//! The table renders only the rows inside the scroll viewport (plus overscan) between two spacers
//! sized from a fixed row height, so cost is independent of the row count. Display order lives in
//! [`TableState`]: call [`TableState::apply`] whenever rows are replaced; sort changes re-apply
//! automatically through [`TableState::update`].

mod column;
mod state;
mod tree;
mod view;

pub use super::context_area::ContextTrigger;
pub use column::{Cell, CellFn, Column, ColumnWidth, PaletteCellFn, SortDirection};
pub use state::{visible_range, Outcome, RowMetrics, TableKey, TableMessage, TableState};
pub use tree::{ExpandSet, TreeInfo, TreeNode, TreeRow, TreeRows};
#[cfg(test)]
pub(crate) use view::assert_headers_do_not_overlap;
pub use view::table;
