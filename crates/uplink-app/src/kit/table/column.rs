use std::cmp::Ordering;

use iced::Element;

use crate::theme::Palette;

/// Renders one cell. The element may borrow from the row.
pub type CellFn<R, M> = for<'a> fn(&'a R) -> Element<'a, M>;

/// Renders one cell with the active palette, for badges, buttons and other styled content.
pub type PaletteCellFn<R, M> = for<'a> fn(&'a R, Palette) -> Element<'a, M>;

pub enum Cell<R, M> {
    Plain(CellFn<R, M>),
    Styled(PaletteCellFn<R, M>),
}

impl<R, M> Cell<R, M> {
    pub fn render<'a>(&self, row: &'a R, palette: Palette) -> Element<'a, M> {
        match self {
            Cell::Plain(cell) => cell(row),
            Cell::Styled(cell) => cell(row, palette),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColumnWidth {
    Fixed(f32),
    Fill(u16),
}

/// Narrowest a filling column gets before the table scrolls sideways instead.
pub const MIN_FILL_WIDTH: f32 = 80.0;

pub struct Column<R, M> {
    pub id: &'static str,
    pub title: &'static str,
    pub width: ColumnWidth,
    pub resizable: bool,
    pub sort: Option<fn(&R, &R) -> Ordering>,
    /// Rows this reports as unknown sort after every known row in both directions.
    pub unknown: Option<fn(&R) -> bool>,
    pub cell: Cell<R, M>,
}

impl<R, M> Column<R, M> {
    pub fn new(id: &'static str, title: &'static str, cell: CellFn<R, M>) -> Self {
        Self::with_cell(id, title, Cell::Plain(cell))
    }

    /// Like [`Column::new`], with the palette passed to the cell renderer.
    pub fn new_with(id: &'static str, title: &'static str, cell: PaletteCellFn<R, M>) -> Self {
        Self::with_cell(id, title, Cell::Styled(cell))
    }

    fn with_cell(id: &'static str, title: &'static str, cell: Cell<R, M>) -> Self {
        Self {
            id,
            title,
            width: ColumnWidth::Fill(1),
            resizable: false,
            sort: None,
            unknown: None,
            cell,
        }
    }

    pub fn fixed(mut self, width: f32) -> Self {
        self.width = ColumnWidth::Fixed(width);
        self
    }

    pub fn fill(mut self, portion: u16) -> Self {
        self.width = ColumnWidth::Fill(portion.max(1));
        self
    }

    /// Allows dragging the column's right edge; only effective for fixed-width columns.
    pub fn resizable(mut self) -> Self {
        self.resizable = true;
        self
    }

    pub fn sortable(mut self, compare: fn(&R, &R) -> Ordering) -> Self {
        self.sort = Some(compare);
        self
    }

    /// Like [`Column::sortable`], but rows for which `is_unknown` holds stay last whichever
    /// direction is active; `compare` only orders the known rows among themselves.
    pub fn sortable_unknown_last(
        mut self,
        is_unknown: fn(&R) -> bool,
        compare: fn(&R, &R) -> Ordering,
    ) -> Self {
        self.sort = Some(compare);
        self.unknown = Some(is_unknown);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(_: &u32) -> Element<'_, ()> {
        iced::widget::space().into()
    }

    fn styled(row: &u32, palette: Palette) -> Element<'_, ()> {
        let _ = (row, palette);
        iced::widget::space().into()
    }

    #[test]
    fn both_constructors_render_and_share_defaults() {
        let p = Palette::default();
        let a = Column::<u32, ()>::new("a", "A", plain).fixed(40.0);
        let b = Column::<u32, ()>::new_with("b", "B", styled);
        assert!(matches!(a.cell, Cell::Plain(_)));
        assert!(matches!(b.cell, Cell::Styled(_)));
        assert_eq!(a.width, ColumnWidth::Fixed(40.0));
        assert_eq!(b.width, ColumnWidth::Fill(1));
        let _ = a.cell.render(&1, p);
        let _ = b.cell.render(&1, p);
    }
}
