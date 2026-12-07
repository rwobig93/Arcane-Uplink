//! Kit component: bordered list rows.
//!
//! [`ListRow`] is the single surface for a plain list row: a thin border at rest, accent washes
//! on hover and when selected, and Tab focus through [`focus_button`]. [`List`] stacks rows under
//! an optional header. Tables use `kit::table` instead.

use iced::widget::{column, container, row};
use iced::{Alignment, Background, Element, Length, Padding, Theme};

use super::focus_button::focus_button;
use crate::theme::color::with_alpha;
use crate::theme::Palette;

const ROW_RADIUS: f32 = 8.0;
const ROW_PADDING: [f32; 2] = [8.0, 10.0];
const SPACING: f32 = 6.0;

/// One bordered row. Without [`ListRow::on_press`] the row is a plain surface.
pub struct ListRow<'a, M> {
    content: Element<'a, M>,
    leading: Option<Element<'a, M>>,
    selected: bool,
    on_press: Option<M>,
    highlight: f32,
    padding: Padding,
}

impl<'a, M: Clone + 'a> ListRow<'a, M> {
    pub fn new(content: impl Into<Element<'a, M>>) -> Self {
        Self {
            content: content.into(),
            leading: None,
            selected: false,
            on_press: None,
            highlight: 0.0,
            padding: Padding::from(ROW_PADDING),
        }
    }

    /// Marks the row as the current choice.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn on_press(mut self, message: M) -> Self {
        self.on_press = Some(message);
        self
    }

    /// Overrides the fill with the accent at `alpha` (a fresh-arrival flash); zero keeps the
    /// state fill.
    pub fn highlight(mut self, alpha: f32) -> Self {
        self.highlight = alpha;
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.padding = padding.into();
        self
    }

    /// Control that sits beside the clickable surface inside the row border (a selection
    /// checkbox), so using it never triggers the row press.
    pub fn leading(mut self, leading: impl Into<Element<'a, M>>) -> Self {
        self.leading = Some(leading.into());
        self
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let Self {
            content,
            leading,
            selected,
            on_press,
            highlight,
            padding,
        } = self;

        let Some(leading) = leading else {
            return surface(p, content, selected, on_press, highlight, padding, true);
        };
        // The border and idle fill belong to the container; the button only adds the hover and
        // selected wash, so the checkbox stays inside the same edge without being part of the press.
        let press = surface(p, content, selected, on_press, highlight, padding, false);
        container(row![leading, press].spacing(10).align_y(Alignment::Center))
            .padding([0.0, 4.0])
            .width(Length::Fill)
            .style(p.list_surface())
            .into()
    }
}

fn surface<'a, M: Clone + 'a>(
    p: Palette,
    content: Element<'a, M>,
    selected: bool,
    on_press: Option<M>,
    highlight: f32,
    padding: Padding,
    bordered: bool,
) -> Element<'a, M> {
    let base = p.list_row(selected);
    let quiet = p.row_button(selected);
    focus_button(p, content)
        .ring_radius(ROW_RADIUS)
        .width(Length::Fill)
        .padding(padding)
        .on_press_maybe(on_press)
        .style(move |theme: &Theme, status| {
            let mut style = if bordered {
                base(theme, status)
            } else {
                quiet(theme, status)
            };
            if highlight > 0.0 {
                style.background = Some(Background::Color(with_alpha(p.accent, highlight)));
            }
            style
        })
        .into()
}

/// A column of [`ListRow`]s under an optional header.
pub struct List<'a, M> {
    header: Option<Element<'a, M>>,
    rows: Vec<Element<'a, M>>,
}

impl<'a, M: Clone + 'a> List<'a, M> {
    pub fn new() -> Self {
        Self {
            header: None,
            rows: Vec::new(),
        }
    }

    pub fn header(mut self, header: impl Into<Element<'a, M>>) -> Self {
        self.header = Some(header.into());
        self
    }

    pub fn push(mut self, row: impl Into<Element<'a, M>>) -> Self {
        self.rows.push(row.into());
        self
    }

    pub fn extend(mut self, rows: impl IntoIterator<Item = Element<'a, M>>) -> Self {
        self.rows.extend(rows);
        self
    }

    pub fn view(self) -> Element<'a, M> {
        let mut list = column![].spacing(SPACING).width(Length::Fill);
        if let Some(header) = self.header {
            list = list.push(header);
        }
        list.extend(self.rows).into()
    }
}

impl<'a, M: Clone + 'a> Default for List<'a, M> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use iced::widget::text;

    use super::*;

    fn row_of(label: &str) -> ListRow<'_, u8> {
        ListRow::new(text(label))
    }

    #[test]
    fn rows_build_in_every_variant() {
        let p = Palette::default();
        let _ = row_of("plain").view(p);
        let _ = row_of("pressable").on_press(1).selected(true).view(p);
        let _ = row_of("flash").on_press(1).highlight(0.2).view(p);
        let _ = row_of("with control")
            .leading(text("x"))
            .on_press(1)
            .highlight(0.2)
            .view(p);
    }

    #[test]
    fn list_builds_with_and_without_header() {
        let p = Palette::default();
        let rows = |n: u8| (0..n).map(|i| row_of("row").on_press(i).view(p));
        let _ = List::<u8>::new().view();
        let _ = List::new().extend(rows(3)).view();
        let _ = List::new().header(text("Header")).extend(rows(3)).view();
        let _ = List::<u8>::new().header(text("Header")).view();
    }
}
