//! Kit component: a bordered list of excluded items, each with an X that removes it.
//!
//! Rows show a title over a muted subtitle (a path or an id); long subtitles are cut with the
//! full text in a tooltip. The X is a Tab-focusable Ghost button. A list given an editor also
//! shows a pattern text input with an error line per row that carries one, and an "Add pattern"
//! button. Generic over the item text, so any page can list exclusions without depending on
//! what is excluded.

use std::rc::Rc;

use iced::widget::{column, container, row, text, text_input};
use iced::{Alignment, Element, Length};

use super::focus_button::focus_button;
use super::form::small_button;
use super::icon::Icon;
use super::list::List;
use super::tooltip::Tooltip;
use crate::format::text::truncate_chars;
use crate::theme::{ButtonKind, Palette};

/// Subtitles longer than this many characters are cut and shown whole in a tooltip.
const SUBTITLE_MAX_CHARS: usize = 96;

pub const REMOVE_TOOLTIP: &str = "Remove exclusion";
pub const ADD_PATTERN: &str = "Add pattern";

/// The pattern text input of one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternField {
    pub value: String,
    pub placeholder: String,
    pub error: Option<String>,
}

impl PatternField {
    pub fn new(value: impl Into<String>, placeholder: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            placeholder: placeholder.into(),
            error: None,
        }
    }

    pub fn error(mut self, error: Option<String>) -> Self {
        self.error = error;
        self
    }
}

/// The text of one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusionItem {
    pub title: String,
    /// Shown under the title; empty hides the line.
    pub subtitle: String,
    /// A short muted note beside the title.
    pub tag: Option<String>,
    /// Shown as an input when the list has an editor.
    pub pattern: Option<PatternField>,
}

impl ExclusionItem {
    pub fn new(title: impl Into<String>, subtitle: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: subtitle.into(),
            tag: None,
            pattern: None,
        }
    }

    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.tag = Some(tag.into());
        self
    }

    pub fn pattern(mut self, pattern: PatternField) -> Self {
        self.pattern = Some(pattern);
        self
    }
}

/// What the list sends when a pattern input changes or a row is added.
struct Editor<'a, M> {
    on_edit: Rc<dyn Fn(usize, String) -> M + 'a>,
    on_add: M,
}

pub struct ExclusionList<'a, M> {
    items: Vec<ExclusionItem>,
    on_remove: Box<dyn Fn(usize) -> M + 'a>,
    editor: Option<Editor<'a, M>>,
    editable: bool,
    empty_text: String,
}

impl<'a, M: Clone + 'a> ExclusionList<'a, M> {
    /// `on_remove` receives the index of the row whose X was pressed.
    pub fn new(items: Vec<ExclusionItem>, on_remove: impl Fn(usize) -> M + 'a) -> Self {
        Self {
            items,
            on_remove: Box::new(on_remove),
            editor: None,
            editable: true,
            empty_text: "Nothing is excluded".to_owned(),
        }
    }

    /// Shows the pattern inputs and the Add pattern button. `on_edit` receives the row index
    /// and the new text.
    pub fn editor(mut self, on_edit: impl Fn(usize, String) -> M + 'a, on_add: M) -> Self {
        self.editor = Some(Editor {
            on_edit: Rc::new(on_edit),
            on_add,
        });
        self
    }

    /// A read-only list shows the X buttons and the editor controls disabled.
    pub fn editable(mut self, editable: bool) -> Self {
        self.editable = editable;
        self
    }

    pub fn empty_text(mut self, empty_text: impl Into<String>) -> Self {
        self.empty_text = empty_text.into();
        self
    }

    /// The message the X of row `index` sends, or `None` when it is disabled.
    pub fn remove_message(&self, index: usize) -> Option<M> {
        (self.editable && index < self.items.len()).then(|| (self.on_remove)(index))
    }

    /// The message typing `text` into the input of row `index` sends, or `None` when there is
    /// no editor, the list is read-only or the row has no input.
    pub fn edit_message(&self, index: usize, text: String) -> Option<M> {
        let editor = self.editor.as_ref().filter(|_| self.editable)?;
        self.items.get(index)?.pattern.as_ref()?;
        Some((editor.on_edit)(index, text))
    }

    /// The message of the Add pattern button, or `None` when it is disabled or absent.
    pub fn add_message(&self) -> Option<M> {
        self.editor
            .as_ref()
            .filter(|_| self.editable)
            .map(|editor| editor.on_add.clone())
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let list: Element<'a, M> = if self.items.is_empty() {
            container(text(self.empty_text.clone()).size(12).color(p.text_muted))
                .padding([8, 10])
                .width(Length::Fill)
                .style(p.list_surface())
                .into()
        } else {
            let rows: Vec<Element<'a, M>> = (0..self.items.len())
                .map(|index| self.row(index, p))
                .collect();
            List::new().extend(rows).view()
        };
        if self.editor.is_none() {
            return list;
        }
        let add = small_button(p, ADD_PATTERN, ButtonKind::Ghost, self.add_message());
        column![list, add].spacing(8).into()
    }

    fn row(&self, index: usize, p: Palette) -> Element<'a, M> {
        let item = &self.items[index];
        let mut title = row![text(item.title.clone()).size(13).color(p.text)]
            .spacing(8)
            .align_y(Alignment::Center);
        if let Some(tag) = &item.tag {
            title = title.push(text(tag.clone()).size(12).color(p.text_muted));
        }
        let mut labels = column![title].spacing(2).width(Length::Fill);
        if !item.subtitle.is_empty() {
            let cut = truncate_chars(&item.subtitle, SUBTITLE_MAX_CHARS);
            let subtitle = text(cut.to_string()).size(12).color(p.text_secondary);
            labels = labels.push(if cut.len() == item.subtitle.len() {
                Element::from(subtitle)
            } else {
                Tooltip::new(subtitle, item.subtitle.clone()).view(p)
            });
        }
        if let (Some(editor), Some(field)) = (&self.editor, &item.pattern) {
            let editable = self.editable;
            let input = text_input(&field.placeholder, &field.value)
                .on_input_maybe(editable.then(|| {
                    let on_edit = Rc::clone(&editor.on_edit);
                    move |value| on_edit(index, value)
                }))
                .size(13)
                .padding([6, 10])
                .width(Length::Fill)
                .style(p.text_input());
            labels = labels.push(input);
            if let Some(error) = &field.error {
                labels = labels.push(text(error.clone()).size(12).color(p.danger));
            }
        }
        let remove = focus_button(p, Icon::X.view(14.0, p.text_secondary))
            .padding([4, 8])
            .style(p.button(ButtonKind::Ghost))
            .on_press_maybe(self.remove_message(index));
        let remove = Tooltip::new(remove, REMOVE_TOOLTIP).view(p);
        container(row![labels, remove].spacing(8).align_y(Alignment::Center))
            .padding([8, 10])
            .width(Length::Fill)
            .style(p.list_surface())
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<ExclusionItem> {
        vec![
            ExclusionItem::new("chrome.exe", r"C:\Program Files\Google\Chrome\chrome.exe"),
            ExclusionItem::new("backup", "x".repeat(SUBTITLE_MAX_CHARS * 2)),
            ExclusionItem::new("no subtitle", ""),
        ]
    }

    #[test]
    fn builds_empty_with_rows_and_read_only() {
        let p = Palette::default();
        let _ = ExclusionList::<usize>::new(Vec::new(), |i| i)
            .empty_text("No apps are excluded")
            .view(p);
        let _ = ExclusionList::new(items(), |i| i).view(p);
        let _ = ExclusionList::new(items(), |i| i).editable(false).view(p);
    }

    #[test]
    fn the_x_sends_its_own_index_and_nothing_when_read_only() {
        let list = ExclusionList::new(items(), |i| i * 10);
        assert_eq!(list.remove_message(0), Some(0));
        assert_eq!(list.remove_message(2), Some(20));
        assert_eq!(list.remove_message(3), None);
        let read_only = ExclusionList::new(items(), |i| i).editable(false);
        assert_eq!(read_only.remove_message(1), None);
    }

    fn editable_items() -> Vec<ExclusionItem> {
        vec![
            ExclusionItem::new("chrome.exe", "C:\\chrome.exe")
                .tag("Exact match")
                .pattern(PatternField::new("", "^C:\\\\chrome\\.exe$")),
            ExclusionItem::new("plain", ""),
            ExclusionItem::new("bad", "").pattern(
                PatternField::new("(", "pattern").error(Some("Not a valid pattern".into())),
            ),
        ]
    }

    #[test]
    fn the_editor_sends_the_row_and_text_and_the_add_button_its_message() {
        let list = ExclusionList::new(editable_items(), |i| (i, String::new()))
            .editor(|i, text| (i, text), (99, "add".into()));
        assert_eq!(list.edit_message(0, "x".into()), Some((0, "x".into())));
        assert_eq!(list.edit_message(2, "y".into()), Some((2, "y".into())));
        assert_eq!(
            list.edit_message(1, "z".into()),
            None,
            "a row without an input"
        );
        assert_eq!(list.edit_message(7, "z".into()), None);
        assert_eq!(list.add_message(), Some((99, "add".into())));
        let _ = list.view(Palette::default());
    }

    #[test]
    fn a_list_without_an_editor_or_read_only_sends_no_edits() {
        let plain = ExclusionList::new(editable_items(), |i| i);
        assert_eq!(plain.edit_message(0, "x".into()), None);
        assert_eq!(plain.add_message(), None);
        let read_only = ExclusionList::new(editable_items(), |i| i)
            .editor(|i, _| i, 99)
            .editable(false);
        assert_eq!(read_only.edit_message(0, "x".into()), None);
        assert_eq!(read_only.add_message(), None);
        assert_eq!(read_only.remove_message(0), None);
        let _ = read_only.view(Palette::default());
        let _ = ExclusionList::<usize>::new(Vec::new(), |i| i)
            .editor(|i, _| i, 1)
            .view(Palette::default());
    }
}
