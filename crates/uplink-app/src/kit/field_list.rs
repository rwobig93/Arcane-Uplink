//! Label and value rows for detail dialogs, usually placed inside a `Section`.

use iced::widget::text::Wrapping;
use iced::widget::{column, row, text, Text};
use iced::{Alignment, Element, Length};

use crate::theme::Palette;

/// Width of the label column.
pub const LABEL_WIDTH: f32 = 140.0;
/// Gap between the label and value columns.
pub const COLUMN_GAP: f32 = 12.0;

pub struct FieldList {
    rows: Vec<(String, String)>,
}

impl FieldList {
    pub fn new<L, V>(rows: impl IntoIterator<Item = (L, V)>) -> Self
    where
        L: Into<String>,
        V: Into<String>,
    {
        Self {
            rows: rows
                .into_iter()
                .map(|(label, value)| (label.into(), value.into()))
                .collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn view<'a, M: 'a>(self, p: Palette) -> Element<'a, M> {
        self.view_with(p, |_| Vec::new())
    }

    /// Like `view`, with the elements `trailing` returns for a row index placed after its value.
    pub fn view_with<'a, M: 'a>(
        self,
        p: Palette,
        mut trailing: impl FnMut(usize) -> Vec<Element<'a, M>>,
    ) -> Element<'a, M> {
        let mut list = column![].spacing(6);
        for (index, (label, value)) in self.rows.into_iter().enumerate() {
            let actions = trailing(index);
            if actions.is_empty() {
                list = list.push(field_row(label, value, p));
                continue;
            }
            let mut line = row![
                text(label)
                    .size(13)
                    .color(p.text_secondary)
                    .width(LABEL_WIDTH),
                value_text(value, p),
            ]
            .spacing(COLUMN_GAP)
            .align_y(Alignment::Center);
            for action in actions {
                line = line.push(action);
            }
            list = list.push(line);
        }
        list.into()
    }
}

/// A value wraps inside unbroken paths and hashes instead of running past its section.
fn value_text<'a>(value: String, p: Palette) -> Text<'a> {
    text(value)
        .size(13)
        .color(p.text)
        .width(Length::Fill)
        .wrapping(Wrapping::WordOrGlyph)
}

/// One label and value row.
pub fn field_row<'a, M: 'a>(
    label: impl Into<String>,
    value: impl Into<String>,
    p: Palette,
) -> Element<'a, M> {
    row![
        text(label.into())
            .size(13)
            .color(p.text_secondary)
            .width(LABEL_WIDTH),
        value_text(value.into(), p),
    ]
    .spacing(COLUMN_GAP)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::modal::test_layout::{height_of, unbroken};

    #[test]
    fn a_value_without_spaces_wraps_in_both_row_kinds() {
        let p = Palette::default();
        let row = |value: String| field_row::<()>("Path", value, p);
        assert!(height_of(row(unbroken()), 500.0) > 1.5 * height_of(row("a".into()), 500.0));

        let list = |value: String| {
            FieldList::new([("Path", value)]).view_with::<()>(p, |_| vec![text("x").into()])
        };
        assert!(height_of(list(unbroken()), 500.0) > 1.5 * height_of(list("a".into()), 500.0));
    }

    #[test]
    fn one_row_is_kept_per_pair() {
        let list = FieldList::new([("Started", "now"), ("Duration", "1 minute")]);
        assert_eq!(list.len(), 2);
        assert!(!list.is_empty());
        assert!(FieldList::new(Vec::<(String, String)>::new()).is_empty());
        let _view: Element<'_, ()> = list.view(Palette::default());
    }
}
