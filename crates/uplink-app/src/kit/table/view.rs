use iced::alignment::Vertical;
use iced::widget::{column, container, mouse_area, row, space, text};
use iced::{mouse, Element, Length, Padding};

use super::super::context_row::ContextRow;
use super::super::focus_button::focus_button;
use super::super::scroll::{gutter_padding, ScrollPage};
use super::column::{Column, ColumnWidth, SortDirection};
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

fn length(width: ColumnWidth) -> Length {
    match width {
        ColumnWidth::Fixed(w) => Length::Fixed(w),
        ColumnWidth::Fill(p) => Length::FillPortion(p),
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
    container(column![
        header(state, columns, palette, wrap),
        container(space().height(1))
            .width(Length::Fill)
            .style(palette.fill(palette.border, 0.0)),
        body(state, rows, columns, palette, tree, wrap),
    ])
    .width(Length::Fill)
    .height(Length::Fill)
    .clip(true)
    .style(palette.table_frame())
    .into()
}

fn header<'a, R, M>(
    state: &'a TableState,
    columns: &'a [Column<R, M>],
    palette: Palette,
    wrap: fn(TableMessage) -> M,
) -> Element<'a, M>
where
    M: Clone + 'a,
{
    let metrics = state.metrics();
    let sort = state.sort();
    let cells = columns.iter().map(|col| {
        let width = state.width_of(col);
        let mut label = row![text(col.title)
            .size(metrics.text_size)
            .color(palette.text_secondary)]
        .spacing(4)
        .align_y(Vertical::Center);
        if let Some((_, dir)) = sort.filter(|(id, _)| *id == col.id) {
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
        if col.resizable && matches!(width, ColumnWidth::Fixed(_)) {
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
            .width(length(width))
            .height(Length::Fill)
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
            columns,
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
    columns: &'a [Column<R, M>],
    palette: Palette,
    tree: Option<fn(&R) -> TreeInfo>,
    wrap: fn(TableMessage) -> M,
) -> Element<'a, M>
where
    M: Clone + 'a,
{
    let metrics = state.metrics();
    let cells = columns.iter().enumerate().map(|(index, col)| {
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
            .width(length(state.width_of(col)))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::scroll::GUTTER;

    #[test]
    fn header_and_body_share_the_gutter() {
        assert_eq!(inset(), gutter_padding());
        assert_eq!(inset().right, GUTTER);
        assert_eq!(inset().left, 0.0);
    }
}
