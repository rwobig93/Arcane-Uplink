use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Range;

use iced::keyboard::key::Named;
use iced::keyboard::Key;
use iced::widget::scrollable::{AbsoluteOffset, Viewport};
use iced::widget::{operation, Id};
use iced::Task;

use super::super::context_area::ContextTrigger;
use super::column::{Column, ColumnWidth, SortDirection};

const MIN_COLUMN_WIDTH: f32 = 40.0;
/// Viewport height assumed until the first scroll event reports the real one.
const DEFAULT_VIEWPORT_HEIGHT: f32 = 800.0;

/// Fixed geometry the virtualiser relies on; every row must render exactly `row_height` tall.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowMetrics {
    pub row_height: f32,
    pub header_height: f32,
    pub text_size: f32,
    /// Extra rows rendered above and below the viewport.
    pub overscan: usize,
}

impl Default for RowMetrics {
    fn default() -> Self {
        Self::scaled(1.0)
    }
}

impl RowMetrics {
    /// Metrics for a theme's typography scale multiplier.
    pub fn scaled(scale: f32) -> Self {
        let scale = scale.clamp(0.5, 3.0);
        Self {
            row_height: (32.0 * scale).round(),
            header_height: (34.0 * scale).round(),
            text_size: 13.0 * scale,
            overscan: 6,
        }
    }
}

#[derive(Debug, Clone)]
pub enum TableMessage {
    Scrolled(Viewport),
    Sort(&'static str),
    Select(usize),
    Activate(usize),
    Toggle(usize),
    ResizeBegin(&'static str),
    ResizeMove(f32),
    ResizeEnd,
    /// A right press or Shift+F10 / Menu key on a row; selects the row first when it is not
    /// the selected one. Only produced when [`TableState::set_row_context`] is on.
    Context {
        row: usize,
        trigger: ContextTrigger,
    },
}

/// What the owner should react to after [`TableState::update`] or [`TableState::navigate`].
/// Row values are indices into the slice last given to [`TableState::apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    None,
    Reordered,
    Selected(usize),
    Activated(usize),
    Toggled(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKey {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
}

impl TableKey {
    pub fn from_key(key: &Key) -> Option<Self> {
        match key {
            Key::Named(Named::ArrowUp) => Some(Self::Up),
            Key::Named(Named::ArrowDown) => Some(Self::Down),
            Key::Named(Named::PageUp) => Some(Self::PageUp),
            Key::Named(Named::PageDown) => Some(Self::PageDown),
            Key::Named(Named::Home) => Some(Self::Home),
            Key::Named(Named::End) => Some(Self::End),
            Key::Named(Named::Enter) => Some(Self::Enter),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ResizeDrag {
    column: &'static str,
    origin_width: f32,
    anchor_x: Option<f32>,
}

pub struct TableState {
    metrics: RowMetrics,
    sort: Option<(&'static str, SortDirection)>,
    scroll_offset: f32,
    viewport_height: f32,
    selected: Option<usize>,
    widths: HashMap<&'static str, f32>,
    order: Vec<usize>,
    scroll_id: Id,
    pending_scroll: Option<f32>,
    resize: Option<ResizeDrag>,
    row_context: bool,
    sorts_run: usize,
}

impl Default for TableState {
    fn default() -> Self {
        Self::new(RowMetrics::default())
    }
}

impl TableState {
    pub fn new(metrics: RowMetrics) -> Self {
        Self {
            metrics,
            sort: None,
            scroll_offset: 0.0,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            selected: None,
            widths: HashMap::new(),
            order: Vec::new(),
            scroll_id: Id::unique(),
            pending_scroll: None,
            resize: None,
            row_context: false,
            sorts_run: 0,
        }
    }

    /// Whether rows publish [`TableMessage::Context`]; off until the owner opts in.
    pub fn set_row_context(&mut self, enabled: bool) {
        self.row_context = enabled;
    }

    pub fn row_context(&self) -> bool {
        self.row_context
    }

    pub fn metrics(&self) -> RowMetrics {
        self.metrics
    }

    pub fn set_metrics(&mut self, metrics: RowMetrics) {
        self.metrics = metrics;
    }

    pub fn sort(&self) -> Option<(&'static str, SortDirection)> {
        self.sort
    }

    pub fn set_sort(&mut self, sort: Option<(&'static str, SortDirection)>) {
        self.sort = sort;
    }

    /// Selected source row index.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn select(&mut self, row: Option<usize>) {
        self.selected = row;
    }

    pub fn scroll_offset(&self) -> f32 {
        self.scroll_offset
    }

    pub fn scroll_id(&self) -> &Id {
        &self.scroll_id
    }

    /// Number of full sorts [`Self::apply`] has performed; refreshes that keep the order skip it.
    pub fn sorts_run(&self) -> usize {
        self.sorts_run
    }

    /// Source row indices in display order.
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn width_of<R, M>(&self, column: &Column<R, M>) -> ColumnWidth {
        match self.widths.get(column.id) {
            Some(w) => ColumnWidth::Fixed(*w),
            None => column.width,
        }
    }

    pub fn set_width(&mut self, column: &'static str, width: f32) {
        self.widths.insert(column, width.max(MIN_COLUMN_WIDTH));
    }

    pub fn is_resizing(&self) -> bool {
        self.resize.is_some()
    }

    /// Range of display positions to render for the current scroll position.
    pub fn visible(&self) -> Range<usize> {
        visible_range(
            self.scroll_offset,
            self.viewport_height,
            self.metrics.row_height,
            self.order.len(),
            self.metrics.overscan,
        )
    }

    /// Recomputes the display order after the rows or the sort changed. The sort is stable and
    /// descending order reverses the comparison, so equal rows keep their source order either way.
    pub fn apply<R, M>(&mut self, rows: &[R], columns: &[Column<R, M>]) {
        let sorting = self.sort.and_then(|(id, dir)| {
            let column = columns.iter().find(|c| c.id == id)?;
            Some((column.sort?, column.unknown, dir))
        });
        if let Some((compare, unknown, dir)) = sorting {
            let cmp = |a: usize, b: usize| {
                let (a, b) = (&rows[a], &rows[b]);
                if let Some(is_unknown) = unknown {
                    match (is_unknown(a), is_unknown(b)) {
                        (true, true) => return Ordering::Equal,
                        (true, false) => return Ordering::Greater,
                        (false, true) => return Ordering::Less,
                        (false, false) => {}
                    }
                }
                let ord = compare(a, b);
                match dir {
                    SortDirection::Ascending => ord,
                    SortDirection::Descending => ord.reverse(),
                }
            };
            // The stable-sort result is unique, so a previous order of the same length that is
            // still strictly ordered (or equal with ascending source index) at every adjacent
            // pair is exactly what a fresh sort would produce; an O(n) check replaces the sort.
            let still_sorted = self.order.len() == rows.len()
                && self.order.windows(2).all(|w| match cmp(w[0], w[1]) {
                    Ordering::Less => true,
                    Ordering::Equal => w[0] < w[1],
                    Ordering::Greater => false,
                });
            if !still_sorted {
                self.order.clear();
                self.order.extend(0..rows.len());
                self.order.sort_by(|&a, &b| cmp(a, b));
                self.sorts_run += 1;
            }
        } else {
            self.order.clear();
            self.order.extend(0..rows.len());
        }
        if self.selected.is_some_and(|s| s >= rows.len()) {
            self.selected = None;
        }
        let max = self.max_offset();
        if self.scroll_offset > max {
            self.scroll_offset = max;
            self.pending_scroll = Some(max);
        }
    }

    pub fn update<R, M>(
        &mut self,
        message: TableMessage,
        rows: &[R],
        columns: &[Column<R, M>],
    ) -> Outcome {
        match message {
            TableMessage::Scrolled(viewport) => {
                self.scroll_offset = viewport.absolute_offset().y;
                self.viewport_height = viewport.bounds().height;
                Outcome::None
            }
            TableMessage::Sort(id) => {
                if columns.iter().any(|c| c.id == id && c.sort.is_some()) {
                    self.sort = Self::next_sort(self.sort, id);
                    self.apply(rows, columns);
                    Outcome::Reordered
                } else {
                    Outcome::None
                }
            }
            TableMessage::Select(row) => {
                self.selected = Some(row);
                Outcome::Selected(row)
            }
            TableMessage::Activate(row) => {
                self.selected = Some(row);
                Outcome::Activated(row)
            }
            TableMessage::Toggle(row) => Outcome::Toggled(row),
            TableMessage::Context { row, .. } => {
                if self.selected == Some(row) {
                    Outcome::None
                } else {
                    self.selected = Some(row);
                    Outcome::Selected(row)
                }
            }
            TableMessage::ResizeBegin(id) => {
                self.resize = columns
                    .iter()
                    .find(|c| c.id == id && c.resizable)
                    .and_then(|c| match self.width_of(c) {
                        ColumnWidth::Fixed(w) => Some(ResizeDrag {
                            column: c.id,
                            origin_width: w,
                            anchor_x: None,
                        }),
                        ColumnWidth::Fill(_) => None,
                    });
                Outcome::None
            }
            TableMessage::ResizeMove(x) => {
                if let Some(drag) = self.resize.as_mut() {
                    let anchor = *drag.anchor_x.get_or_insert(x);
                    let (column, width) = (drag.column, drag.origin_width + (x - anchor));
                    self.set_width(column, width);
                }
                Outcome::None
            }
            TableMessage::ResizeEnd => {
                self.resize = None;
                Outcome::None
            }
        }
    }

    /// asc -> desc -> none; a different column starts ascending.
    pub fn next_sort(
        current: Option<(&'static str, SortDirection)>,
        id: &'static str,
    ) -> Option<(&'static str, SortDirection)> {
        match current {
            Some((cur, SortDirection::Ascending)) if cur == id => {
                Some((id, SortDirection::Descending))
            }
            Some((cur, SortDirection::Descending)) if cur == id => None,
            _ => Some((id, SortDirection::Ascending)),
        }
    }

    /// Moves the selection along the display order. Queue the resulting scroll with
    /// [`TableState::scroll_task`].
    pub fn navigate(&mut self, key: TableKey) -> Outcome {
        if self.order.is_empty() {
            return Outcome::None;
        }
        let last = self.order.len() - 1;
        let current = self
            .selected
            .and_then(|s| self.order.iter().position(|&i| i == s));
        let page = ((self.viewport_height / self.metrics.row_height).floor() as usize).max(1);
        let target = match (key, current) {
            (TableKey::Enter, Some(pos)) => return Outcome::Activated(self.order[pos]),
            (TableKey::Enter, None) => return Outcome::None,
            (TableKey::Home, _) => 0,
            (TableKey::End, _) => last,
            (TableKey::Down | TableKey::PageDown, None) => 0,
            (TableKey::Up | TableKey::PageUp, None) => last,
            (TableKey::Down, Some(p)) => (p + 1).min(last),
            (TableKey::Up, Some(p)) => p.saturating_sub(1),
            (TableKey::PageDown, Some(p)) => (p + page).min(last),
            (TableKey::PageUp, Some(p)) => p.saturating_sub(page),
        };
        let row = self.order[target];
        self.selected = Some(row);
        self.reveal(target);
        Outcome::Selected(row)
    }

    fn reveal(&mut self, position: usize) {
        let height = self.metrics.row_height;
        let top = position as f32 * height;
        let mut offset = self.scroll_offset;
        if top < offset {
            offset = top;
        } else if top + height > offset + self.viewport_height {
            offset = top + height - self.viewport_height;
        }
        if (offset - self.scroll_offset).abs() > f32::EPSILON {
            self.scroll_offset = offset;
            self.pending_scroll = Some(offset);
        }
    }

    /// Scrolls the body so a display position is visible.
    pub fn scroll_to_position(&mut self, position: usize) {
        self.reveal(position.min(self.order.len().saturating_sub(1)));
    }

    /// Task that applies any scroll queued by keyboard navigation or a shrinking row count.
    pub fn scroll_task<M: Send + 'static>(&mut self) -> Task<M> {
        match self.pending_scroll.take() {
            Some(y) => operation::scroll_to(self.scroll_id.clone(), AbsoluteOffset { x: 0.0, y }),
            None => Task::none(),
        }
    }

    fn max_offset(&self) -> f32 {
        (self.order.len() as f32 * self.metrics.row_height - self.viewport_height).max(0.0)
    }
}

/// Whether the row at display position `position` takes the stripe fill. Parity follows the
/// absolute position, not the offset into the rendered window, so stripes hold still while the
/// virtualised body scrolls.
pub fn is_striped(position: usize) -> bool {
    position % 2 == 1
}

/// Display positions to render: rows intersecting `[offset, offset + viewport)` widened by
/// `overscan` on both sides and clamped to `total`.
pub fn visible_range(
    offset: f32,
    viewport: f32,
    row_height: f32,
    total: usize,
    overscan: usize,
) -> Range<usize> {
    if total == 0 || row_height <= 0.0 {
        return 0..0;
    }
    let offset = offset.max(0.0);
    let first = (offset / row_height).floor() as usize;
    let end = ((offset + viewport.max(0.0)) / row_height).ceil() as usize;
    let start = first.saturating_sub(overscan).min(total);
    let end = end.saturating_add(overscan).min(total);
    start..end.max(start)
}

#[cfg(test)]
mod tests {
    use iced::Element;

    use super::*;

    #[test]
    fn range_at_top() {
        assert_eq!(visible_range(0.0, 100.0, 10.0, 1000, 0), 0..10);
    }

    #[test]
    fn range_in_middle() {
        assert_eq!(visible_range(505.0, 100.0, 10.0, 1000, 0), 50..61);
    }

    #[test]
    fn range_at_bottom_clamps_to_total() {
        assert_eq!(visible_range(9900.0, 100.0, 10.0, 1000, 0), 990..1000);
        assert_eq!(visible_range(50_000.0, 100.0, 10.0, 1000, 3), 1000..1000);
    }

    #[test]
    fn overscan_widens_both_sides_and_clamps() {
        assert_eq!(visible_range(0.0, 100.0, 10.0, 1000, 5), 0..15);
        assert_eq!(visible_range(500.0, 100.0, 10.0, 1000, 5), 45..65);
        assert_eq!(visible_range(9900.0, 100.0, 10.0, 1000, 5), 985..1000);
    }

    #[test]
    fn range_of_empty_table_is_empty() {
        assert_eq!(visible_range(0.0, 100.0, 10.0, 0, 5), 0..0);
    }

    #[test]
    fn stripes_follow_absolute_position_at_any_scroll_offset() {
        // Rendered windows start at different positions as the body scrolls; the stripe of a
        // given position never changes.
        let striped = |range: Range<usize>| -> Vec<usize> {
            range.filter(|&position| is_striped(position)).collect()
        };
        let top = visible_range(0.0, 100.0, 10.0, 1000, 0);
        let middle = visible_range(505.0, 100.0, 10.0, 1000, 0);
        let odd_start = visible_range(15.0, 100.0, 10.0, 1000, 0);
        assert_eq!(striped(top), [1, 3, 5, 7, 9]);
        assert_eq!(striped(middle), [51, 53, 55, 57, 59]);
        assert_eq!(striped(odd_start), [1, 3, 5, 7, 9, 11]);
        assert!(!is_striped(0) && is_striped(1) && !is_striped(998) && is_striped(999));
    }

    #[test]
    fn spacers_and_visible_range_are_independent_of_striping() {
        let rows: Vec<(u32, u32)> = (0..100).map(|i| (i, i)).collect();
        let cols = columns();
        let mut state = TableState::new(RowMetrics {
            row_height: 10.0,
            overscan: 0,
            ..RowMetrics::default()
        });
        state.apply(&rows, &cols);
        let range = state.visible();
        let top = range.start as f32 * state.metrics().row_height;
        let bottom = (state.len() - range.end) as f32 * state.metrics().row_height;
        assert_eq!(range, 0..80);
        assert_eq!((top, bottom), (0.0, 200.0));
        assert_eq!(top + range.len() as f32 * 10.0 + bottom, 1000.0);
    }

    fn cell(_: &(u32, u32)) -> Element<'_, ()> {
        iced::widget::space().into()
    }

    fn columns() -> Vec<Column<(u32, u32), ()>> {
        vec![
            Column::new("group", "Group", cell).sortable(|a, b| a.0.cmp(&b.0)),
            Column::new("plain", "Plain", cell),
        ]
    }

    #[test]
    fn sort_cycles_asc_desc_none_and_resets_on_new_column() {
        let a = TableState::next_sort(None, "x");
        assert_eq!(a, Some(("x", SortDirection::Ascending)));
        let d = TableState::next_sort(a, "x");
        assert_eq!(d, Some(("x", SortDirection::Descending)));
        assert_eq!(TableState::next_sort(d, "x"), None);
        assert_eq!(
            TableState::next_sort(d, "y"),
            Some(("y", SortDirection::Ascending))
        );
    }

    #[test]
    fn sort_is_stable_in_both_directions() {
        // (group, source position)
        let rows = vec![(2, 0), (1, 1), (2, 2), (1, 3), (2, 4)];
        let cols = columns();
        let mut state = TableState::default();

        state.update(TableMessage::Sort("group"), &rows, &cols);
        assert_eq!(state.order(), [1, 3, 0, 2, 4]);

        state.update(TableMessage::Sort("group"), &rows, &cols);
        assert_eq!(state.order(), [0, 2, 4, 1, 3]);

        state.update(TableMessage::Sort("group"), &rows, &cols);
        assert_eq!(state.order(), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn refresh_skips_the_sort_when_only_unsorted_values_change() {
        let mut rows = vec![(2, 0), (1, 1), (2, 2), (1, 3)];
        let cols = columns();
        let mut state = TableState::default();
        state.update(TableMessage::Sort("group"), &rows, &cols);
        assert_eq!(state.sorts_run(), 1);
        let order = state.order().to_vec();

        for row in &mut rows {
            row.1 += 10;
        }
        state.apply(&rows, &cols);
        assert_eq!(state.sorts_run(), 1);
        assert_eq!(state.order(), order);
    }

    #[test]
    fn refresh_sorts_when_keys_rows_or_sort_change() {
        let mut rows = vec![(2, 0), (1, 1), (2, 2), (1, 3)];
        let cols = columns();
        let mut state = TableState::default();
        state.update(TableMessage::Sort("group"), &rows, &cols);
        assert_eq!(state.order(), [1, 3, 0, 2]);

        rows[1].0 = 3;
        state.apply(&rows, &cols);
        assert_eq!(state.sorts_run(), 2);
        assert_eq!(state.order(), [3, 0, 2, 1]);

        rows.push((0, 4));
        state.apply(&rows, &cols);
        assert_eq!(state.sorts_run(), 3);
        assert_eq!(state.order(), [4, 3, 0, 2, 1]);

        rows.remove(0);
        state.apply(&rows, &cols);
        assert_eq!(state.sorts_run(), 4);
        assert_eq!(state.order(), [3, 2, 1, 0]);

        state.update(TableMessage::Sort("group"), &rows, &cols);
        assert_eq!(state.sorts_run(), 5);
        assert_eq!(state.order(), [0, 1, 2, 3]);
    }

    #[test]
    fn unknown_rows_stay_last_in_both_directions() {
        // (value, source position); 0 stands for unknown
        let rows = vec![(0, 0), (2, 1), (0, 2), (1, 3), (3, 4)];
        let cols: Vec<Column<(u32, u32), ()>> =
            vec![Column::new("v", "V", cell)
                .sortable_unknown_last(|r| r.0 == 0, |a, b| a.0.cmp(&b.0))];
        let mut state = TableState::default();

        state.update(TableMessage::Sort("v"), &rows, &cols);
        assert_eq!(state.order(), [3, 1, 4, 0, 2]);

        state.update(TableMessage::Sort("v"), &rows, &cols);
        assert_eq!(state.order(), [4, 1, 3, 0, 2]);
    }

    #[test]
    fn sorting_unsortable_column_is_ignored() {
        let rows = vec![(1, 0), (2, 1)];
        let cols = columns();
        let mut state = TableState::default();
        state.apply(&rows, &cols);
        assert_eq!(
            state.update(TableMessage::Sort("plain"), &rows, &cols),
            Outcome::None
        );
        assert_eq!(state.sort(), None);
    }

    #[test]
    fn a_row_context_request_selects_an_unselected_row_only() {
        let rows = vec![(1, 0), (2, 1)];
        let cols = columns();
        let mut state = TableState::default();
        state.apply(&rows, &cols);
        assert!(!state.row_context());
        state.set_row_context(true);
        let trigger = ContextTrigger::Pointer(iced::Point::new(5.0, 6.0));
        assert_eq!(
            state.update(TableMessage::Context { row: 1, trigger }, &rows, &cols),
            Outcome::Selected(1)
        );
        assert_eq!(state.selected(), Some(1));
        assert_eq!(
            state.update(TableMessage::Context { row: 1, trigger }, &rows, &cols),
            Outcome::None
        );
        assert_eq!(state.selected(), Some(1));
    }

    #[test]
    fn keyboard_moves_along_display_order() {
        let rows = vec![(2, 0), (1, 1), (3, 2)];
        let cols = columns();
        let mut state = TableState::default();
        state.update(TableMessage::Sort("group"), &rows, &cols);
        assert_eq!(state.order(), [1, 0, 2]);

        assert_eq!(state.navigate(TableKey::Down), Outcome::Selected(1));
        assert_eq!(state.navigate(TableKey::Down), Outcome::Selected(0));
        assert_eq!(state.navigate(TableKey::End), Outcome::Selected(2));
        assert_eq!(state.navigate(TableKey::Down), Outcome::Selected(2));
        assert_eq!(state.navigate(TableKey::Up), Outcome::Selected(0));
        assert_eq!(state.navigate(TableKey::Home), Outcome::Selected(1));
        assert_eq!(state.navigate(TableKey::Enter), Outcome::Activated(1));
    }

    #[test]
    fn navigation_scrolls_selection_into_view() {
        let rows: Vec<(u32, u32)> = (0..100).map(|i| (i, i)).collect();
        let cols = columns();
        let mut state = TableState::new(RowMetrics {
            row_height: 10.0,
            ..RowMetrics::default()
        });
        state.apply(&rows, &cols);
        state.navigate(TableKey::End);
        assert_eq!(state.scroll_offset(), 100.0 * 10.0 - 800.0);
    }

    #[test]
    fn resize_tracks_drag_delta_and_clamps_to_minimum() {
        let rows: Vec<(u32, u32)> = vec![];
        let cols = vec![Column::<(u32, u32), ()>::new("c", "C", cell)
            .fixed(100.0)
            .resizable()];
        let mut state = TableState::default();
        state.update(TableMessage::ResizeBegin("c"), &rows, &cols);
        state.update(TableMessage::ResizeMove(10.0), &rows, &cols);
        state.update(TableMessage::ResizeMove(30.0), &rows, &cols);
        assert_eq!(state.width_of(&cols[0]), ColumnWidth::Fixed(120.0));
        state.update(TableMessage::ResizeMove(-500.0), &rows, &cols);
        assert_eq!(
            state.width_of(&cols[0]),
            ColumnWidth::Fixed(MIN_COLUMN_WIDTH)
        );
        state.update(TableMessage::ResizeEnd, &rows, &cols);
        assert!(!state.is_resizing());
    }
}
