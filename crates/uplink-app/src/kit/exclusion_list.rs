//! Kit component: a bordered list of excluded items, each with an X that removes it.
//!
//! Rows show a title over a muted subtitle (a path or an id); long subtitles are cut with the
//! full text in a tooltip. The X is a Tab-focusable Ghost button. Generic over the item text, so
//! any page can list exclusions without depending on what is excluded.

use iced::widget::{column, container, row, text};
use iced::{Alignment, Element, Length};

use super::focus_button::focus_button;
use super::icon::Icon;
use super::list::List;
use super::tooltip::Tooltip;
use crate::format::text::truncate_chars;
use crate::theme::{ButtonKind, Palette};

/// Subtitles longer than this many characters are cut and shown whole in a tooltip.
const SUBTITLE_MAX_CHARS: usize = 96;

pub const REMOVE_TOOLTIP: &str = "Remove exclusion";

/// The text of one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusionItem {
    pub title: String,
    /// Shown under the title; empty hides the line.
    pub subtitle: String,
}

impl ExclusionItem {
    pub fn new(title: impl Into<String>, subtitle: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: subtitle.into(),
        }
    }
}

pub struct ExclusionList<'a, M> {
    items: Vec<ExclusionItem>,
    on_remove: Box<dyn Fn(usize) -> M + 'a>,
    editable: bool,
    empty_text: String,
}

impl<'a, M: Clone + 'a> ExclusionList<'a, M> {
    /// `on_remove` receives the index of the row whose X was pressed.
    pub fn new(items: Vec<ExclusionItem>, on_remove: impl Fn(usize) -> M + 'a) -> Self {
        Self {
            items,
            on_remove: Box::new(on_remove),
            editable: true,
            empty_text: "Nothing is excluded".to_owned(),
        }
    }

    /// A read-only list shows the X buttons disabled.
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

    pub fn view(self, p: Palette) -> Element<'a, M> {
        if self.items.is_empty() {
            return container(text(self.empty_text).size(12).color(p.text_muted))
                .padding([8, 10])
                .width(Length::Fill)
                .style(p.list_surface())
                .into();
        }
        let rows: Vec<Element<'a, M>> = (0..self.items.len())
            .map(|index| self.row(index, p))
            .collect();
        List::new().extend(rows).view()
    }

    fn row(&self, index: usize, p: Palette) -> Element<'a, M> {
        let item = &self.items[index];
        let mut labels = column![text(item.title.clone()).size(13).color(p.text)]
            .spacing(2)
            .width(Length::Fill);
        if !item.subtitle.is_empty() {
            let cut = truncate_chars(&item.subtitle, SUBTITLE_MAX_CHARS);
            let subtitle = text(cut.to_string()).size(12).color(p.text_secondary);
            labels = labels.push(if cut.len() == item.subtitle.len() {
                Element::from(subtitle)
            } else {
                Tooltip::new(subtitle, item.subtitle.clone()).view(p)
            });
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
}
