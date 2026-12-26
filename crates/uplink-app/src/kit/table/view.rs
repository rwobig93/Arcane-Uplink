use iced::alignment::Vertical;
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::{column, container, mouse_area, responsive, row, scrollable, space, text};
use iced::{mouse, Element, Length, Padding};

use super::super::context_row::ContextRow;
use super::super::ellipsis::Ellipsis;
use super::super::focus_button::focus_button;
use super::super::scroll::{gutter_padding, ScrollPage, GUTTER};
use super::column::{Column, ColumnWidth, SortDirection, MIN_FILL_WIDTH};
use super::state::{is_striped, TableMessage, TableState};
use super::tree::TreeInfo;
use crate::theme::style::ButtonKind;
use crate::theme::Palette;

const CELL_PADDING: f32 = 8.0;
const RESIZE_HANDLE: f32 = 6.0;
const INDENT: f32 = 16.0;

/// Right inset shared by the header bar and the scrolling body so columns stay aligned.
fn inset() -> Padding {
    gutter_padding()
}

/// Pixel width of each column in `available` space: fixed columns keep theirs, the others
/// share the rest by portion but never get narrower than [`MIN_FILL_WIDTH`].
fn column_widths(widths: &[ColumnWidth], available: f32) -> Vec<f32> {
    let mut out = vec![None; widths.len()];
    let mut remaining = available;
    for (slot, width) in out.iter_mut().zip(widths) {
        if let ColumnWidth::Fixed(w) = *width {
            *slot = Some(w);
            remaining -= w;
        }
    }
    loop {
        let portions: f32 = out
            .iter()
            .zip(widths)
            .filter_map(|(slot, width)| match (slot, width) {
                (None, ColumnWidth::Fill(p)) => Some(f32::from(*p)),
                _ => None,
            })
            .sum();
        let per_portion = remaining.max(0.0) / portions.max(1.0);
        let mut pinned = false;
        for (slot, width) in out.iter_mut().zip(widths) {
            if let (None, ColumnWidth::Fill(p)) = (&slot, width) {
                if per_portion * f32::from(*p) < MIN_FILL_WIDTH {
                    *slot = Some(MIN_FILL_WIDTH);
                    remaining -= MIN_FILL_WIDTH;
                    pinned = true;
                    break;
                }
            }
        }
        if !pinned {
            return out
                .iter()
                .zip(widths)
                .map(|(slot, width)| match (slot, width) {
                    (Some(w), _) | (None, ColumnWidth::Fixed(w)) => *w,
                    (None, ColumnWidth::Fill(p)) => per_portion * f32::from(*p),
                })
                .collect();
        }
    }
}

/// Builds the table: a sticky header above a virtualised scrollable body.
///
/// `rows` must be the slice last passed to [`TableState::apply`]. `tree` supplies the indent and
/// chevron of the first column for flattened tree rows. `wrap` lifts table messages into the
/// owner's message type; route them to [`TableState::update`].
pub fn table<'a, R, M>(
    state: &'a TableState,
    rows: &'a [R],
    columns: &'a [Column<R, M>],
    palette: Palette,
    tree: Option<fn(&R) -> TreeInfo>,
    wrap: fn(TableMessage) -> M,
) -> Element<'a, M>
where
    M: Clone + 'a,
{
    let content = responsive(move |size| {
        let requested: Vec<_> = columns.iter().map(|col| state.width_of(col)).collect();
        let widths = column_widths(&requested, size.width - GUTTER);
        let total = widths.iter().sum::<f32>() + GUTTER;
        let grid = column![
            header(state, columns, &widths, palette, wrap),
            container(space().height(1))
                .width(Length::Fill)
                .style(palette.fill(palette.border, 0.0)),
            body(state, rows, columns, &widths, palette, tree, wrap),
        ]
        .width(total.max(size.width))
        .height(Length::Fill);
        // Always present, so resizing the window never rebuilds the body's scroll state.
        scrollable(grid)
            .direction(Direction::Horizontal(
                Scrollbar::new().width(8).scroller_width(6),
            ))
            .style(palette.scrollable())
            .into()
    });
    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .clip(true)
        .style(palette.table_frame())
        .into()
}

fn header<'a, R, M>(
    state: &'a TableState,
    columns: &'a [Column<R, M>],
    widths: &[f32],
    palette: Palette,
    wrap: fn(TableMessage) -> M,
) -> Element<'a, M>
where
    M: Clone + 'a,
{
    let metrics = state.metrics();
    let sort = state.sort();
    let cells = columns.iter().zip(widths).map(|(col, &width)| {
        let sorted = sort.filter(|(id, _)| *id == col.id);
        let arrow_room = if sorted.is_some() {
            metrics.text_size + 4.0
        } else {
            0.0
        };
        let title_text = Ellipsis::new(col.title, metrics.text_size)
            .color(palette.text_secondary)
            .reserve(arrow_room)
            .view_with(palette);
        let mut label = row![title_text].spacing(4).align_y(Vertical::Center);
        if let Some((_, dir)) = sorted {
            let arrow = match dir {
                SortDirection::Ascending => "\u{25B2}",
                SortDirection::Descending => "\u{25BC}",
            };
            label = label.push(
                text(arrow)
                    .size(metrics.text_size * 0.7)
                    .color(palette.accent),
            );
        }

        let title: Element<'a, M> = if col.sort.is_some() {
            focus_button(palette, label)
                .padding(0)
                .style(palette.button(ButtonKind::Text))
                .on_press(wrap(TableMessage::Sort(col.id)))
                .into()
        } else {
            label.into()
        };

        let mut content = row![container(title)
            .width(Length::Fill)
            .padding([0.0, CELL_PADDING])]
        .align_y(Vertical::Center);
        if col.resizable && matches!(state.width_of(col), ColumnWidth::Fixed(_)) {
            let handle = container(space().width(1).height(Length::Fill))
                .width(RESIZE_HANDLE)
                .height(Length::Fill)
                .padding([6.0, 0.0])
                .style(palette.fill(palette.border_strong, 0.0));
            content = content.push(
                mouse_area(handle)
                    .interaction(mouse::Interaction::ResizingHorizontally)
                    .on_press(wrap(TableMessage::ResizeBegin(col.id))),
            );
        }
        container(content)
            .width(width)
            .height(Length::Fill)
            .clip(true)
            .into()
    });

    let bar = container(row(cells))
        .width(Length::Fill)
        .height(metrics.header_height)
        .padding(inset())
        .style(palette.table_header());

    let mut area = mouse_area(bar).on_release(wrap(TableMessage::ResizeEnd));
    if state.is_resizing() {
        area = area
            .on_move(move |p| wrap(TableMessage::ResizeMove(p.x)))
            .on_exit(wrap(TableMessage::ResizeEnd));
    }
    area.into()
}

fn body<'a, R, M>(
    state: &'a TableState,
    rows: &'a [R],
    columns: &'a [Column<R, M>],
    widths: &[f32],
    palette: Palette,
    tree: Option<fn(&R) -> TreeInfo>,
    wrap: fn(TableMessage) -> M,
) -> Element<'a, M>
where
    M: Clone + 'a,
{
    let metrics = state.metrics();
    let range = state.visible();
    let total = state.len();
    let top = range.start as f32 * metrics.row_height;
    let bottom = (total - range.end) as f32 * metrics.row_height;

    let mut lines = column![space().height(top)];
    for (position, &source) in range.clone().zip(&state.order()[range]) {
        lines = lines.push(data_row(
            state,
            &rows[source],
            source,
            is_striped(position),
            (columns, widths),
            palette,
            tree,
            wrap,
        ));
    }
    lines = lines.push(space().height(bottom));

    ScrollPage::new(lines)
        .id(state.scroll_id().clone())
        .on_scroll(move |viewport| wrap(TableMessage::Scrolled(viewport)))
        .view(palette)
}

fn data_row<'a, R, M>(
    state: &TableState,
    item: &'a R,
    source: usize,
    striped: bool,
    (columns, widths): (&'a [Column<R, M>], &[f32]),
    palette: Palette,
    tree: Option<fn(&R) -> TreeInfo>,
    wrap: fn(TableMessage) -> M,
) -> Element<'a, M>
where
    M: Clone + 'a,
{
    let metrics = state.metrics();
    let cells = columns
        .iter()
        .zip(widths)
        .enumerate()
        .map(|(index, (col, &width))| {
            let mut content = row![].align_y(Vertical::Center);
            if let (0, Some(info)) = (index, tree.map(|f| f(item))) {
                content = content.push(space().width(INDENT * f32::from(info.depth)));
                content = content.push(if info.has_children {
                    let glyph = if info.expanded {
                        "\u{25BE}"
                    } else {
                        "\u{25B8}"
                    };
                    Element::from(
                        focus_button(palette, text(glyph).size(metrics.text_size).center())
                            .padding(0)
                            .width(INDENT)
                            .style(palette.button(ButtonKind::Text))
                            .on_press(wrap(TableMessage::Toggle(source))),
                    )
                } else {
                    space().width(INDENT).into()
                });
            }
            content = content.push(col.cell.render(item, palette));
            container(content)
                .width(width)
                .height(Length::Fill)
                .padding([0.0, CELL_PADDING])
                .align_y(Vertical::Center)
                .clip(true)
                .into()
        });

    let selected = state.selected() == Some(source);
    let line = container(row(cells))
        .width(Length::Fill)
        .height(metrics.row_height)
        .style(move |theme| {
            if selected {
                palette.selection()(theme)
            } else if striped {
                palette.table_stripe()(theme)
            } else {
                iced::widget::container::Style::default()
            }
        });

    let row = mouse_area(line)
        .on_press(wrap(TableMessage::Select(source)))
        .on_double_click(wrap(TableMessage::Activate(source)));
    if !state.row_context() {
        return row.into();
    }
    ContextRow::wrap(row, selected, move |trigger| {
        wrap(TableMessage::Context {
            row: source,
            trigger,
        })
    })
}

/// Lays out the header of `columns` in a table `width` wide and checks that every header stays
/// inside its own column.
#[cfg(test)]
pub(crate) fn assert_headers_do_not_overlap<R, M: Clone + 'static>(
    columns: &[Column<R, M>],
    width: f32,
    wrap: fn(TableMessage) -> M,
) {
    use iced::advanced::layout::Node;

    fn right_edge(node: &Node) -> f32 {
        if node.children().is_empty() {
            return node.bounds().width;
        }
        node.children()
            .iter()
            .map(|child| child.bounds().x + right_edge(child))
            .fold(0.0, f32::max)
    }

    let state = TableState::default();
    let requested: Vec<_> = columns.iter().map(|col| state.width_of(col)).collect();
    let widths = column_widths(&requested, width - GUTTER);
    let total = widths.iter().sum::<f32>() + GUTTER;
    let element = header(&state, columns, &widths, Palette::default(), wrap);
    let root = crate::kit::modal::test_layout::lay_out(element, total.max(width), 200.0);
    let cells = root.children()[0].children();
    assert_eq!(cells.len(), columns.len());
    let mut end = 0.0;
    for (cell, column) in cells.iter().zip(columns) {
        assert!(cell.bounds().x >= end - 0.5, "{}", column.title);
        end = cell.bounds().x + cell.bounds().width;
        let used = right_edge(cell);
        assert!(
            used <= cell.bounds().width + 0.5,
            "{} needs {used} of {}",
            column.title,
            cell.bounds().width
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::column::MIN_FILL_WIDTH;
    use super::*;

    #[test]
    fn fill_columns_share_by_portion_but_keep_a_minimum() {
        use ColumnWidth::{Fill, Fixed};
        assert_eq!(
            column_widths(&[Fixed(100.0), Fill(1), Fill(3)], 500.0),
            [100.0, 100.0, 300.0]
        );
        let squeezed = column_widths(&[Fill(1), Fill(9)], 500.0);
        assert_eq!(squeezed, [MIN_FILL_WIDTH, 500.0 - MIN_FILL_WIDTH]);
        let overflowing = column_widths(&[Fill(1), Fill(2), Fill(1)], 100.0);
        assert_eq!(overflowing, [MIN_FILL_WIDTH; 3]);
    }

    #[test]
    fn header_and_body_share_the_gutter() {
        assert_eq!(inset(), gutter_padding());
        assert_eq!(inset().right, GUTTER);
        assert_eq!(inset().left, 0.0);
    }
}
