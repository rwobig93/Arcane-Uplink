//! Kit component: a pager for paginated lists and tables.
//!
//! [`PagerState`] is plain arithmetic over a page size, a current page and a total; the owning
//! screen keeps it, loads the rows of [`PagerState::range`] and reacts to the messages
//! [`PagerView`] emits. The view is a footer row: a "Showing x-y of N" label on the left, then
//! first, previous, numbered pages with ellipses, next and last. Place it under a
//! [`super::list`] or [`super::table`] container, or use [`PagerView::bare`] outside one.

use iced::widget::{column, container, pick_list, row, space, text};
use iced::{Alignment, Element, Length};

use super::focus_button::focus_button;
use super::tooltip::{Position, Tooltip};
use crate::theme::Palette;

/// Numbered buttons shown around the current page.
const WINDOW: usize = 5;
const BUTTON_PADDING: [f32; 2] = [4.0, 9.0];
const BUTTON_RADIUS: f32 = 8.0;

/// Page position over a known total, independent of any widget or data source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagerState {
    page_size: usize,
    page: usize,
    total: usize,
}

impl PagerState {
    /// A pager on the first page with no rows; a zero `page_size` counts as one.
    pub fn new(page_size: usize) -> Self {
        Self {
            page_size: page_size.max(1),
            page: 0,
            total: 0,
        }
    }

    pub fn page_size(&self) -> usize {
        self.page_size
    }

    /// Zero-based current page.
    pub fn page(&self) -> usize {
        self.page
    }

    pub fn total(&self) -> usize {
        self.total
    }

    /// Number of pages; an empty list still has one.
    pub fn page_count(&self) -> usize {
        self.total.div_ceil(self.page_size).max(1)
    }

    /// Index of the first row of the current page.
    pub fn offset(&self) -> usize {
        self.page * self.page_size
    }

    /// Zero-based `(start, end_exclusive)` rows of the current page.
    pub fn range(&self) -> (usize, usize) {
        let start = self.offset().min(self.total);
        (start, (start + self.page_size).min(self.total))
    }

    /// Updates the total and pulls the page back onto the last page when the list shrank.
    pub fn set_total(&mut self, total: usize) {
        self.total = total;
        self.page = self.page.min(self.page_count() - 1);
    }

    /// Changes the page size, keeping the first visible row on screen.
    pub fn set_page_size(&mut self, page_size: usize) {
        let first_row = self.offset();
        self.page_size = page_size.max(1);
        self.page = (first_row / self.page_size).min(self.page_count() - 1);
    }

    /// Jumps to `page`, clamped to the valid pages.
    pub fn go_to(&mut self, page: usize) {
        self.page = page.min(self.page_count() - 1);
    }

    pub fn next(&mut self) {
        self.go_to(self.page + 1);
    }

    pub fn prev(&mut self) {
        self.page = self.page.saturating_sub(1);
    }

    pub fn can_prev(&self) -> bool {
        self.page > 0
    }

    pub fn can_next(&self) -> bool {
        self.page + 1 < self.page_count()
    }

    /// Back to the first page, for filter or sort changes.
    pub fn reset(&mut self) {
        self.page = 0;
    }

    /// Whether the rows fit on one page.
    pub fn is_single_page(&self) -> bool {
        self.total <= self.page_size
    }

    /// "Showing 26-50 of 1,000", or "No results" when empty.
    pub fn label(&self) -> String {
        if self.total == 0 {
            return "No results".to_owned();
        }
        let (start, end) = self.range();
        format!(
            "Showing {}-{} of {}",
            group_thousands(start + 1),
            group_thousands(end),
            group_thousands(self.total)
        )
    }

    /// Entries of the numbered button strip for the current page.
    pub fn items(&self) -> Vec<PageItem> {
        page_items(self.page, self.page_count())
    }
}

/// One entry of the numbered button strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageItem {
    /// Zero-based page.
    Page(usize),
    Gap,
}

/// First and last page plus a window of [`WINDOW`] pages around `page`; a gap that would hide a
/// single page shows that page instead of an ellipsis.
fn page_items(page: usize, count: usize) -> Vec<PageItem> {
    let last = count - 1;
    let start = page
        .saturating_sub(WINDOW / 2)
        .min(count.saturating_sub(WINDOW));
    let end = (start + WINDOW - 1).min(last);

    let mut items = Vec::new();
    match start {
        0 => {}
        1 => items.push(PageItem::Page(0)),
        2 => items.extend([PageItem::Page(0), PageItem::Page(1)]),
        _ => items.extend([PageItem::Page(0), PageItem::Gap]),
    }
    items.extend((start..=end).map(PageItem::Page));
    match last - end {
        0 => {}
        1 => items.push(PageItem::Page(last)),
        2 => items.extend([PageItem::Page(last - 1), PageItem::Page(last)]),
        _ => items.extend([PageItem::Gap, PageItem::Page(last)]),
    }
    items
}

/// `12345` as "12,345".
pub fn group_thousands(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Starts a pager footer for `state`.
pub fn view<'a, M: Clone + 'a>(state: &PagerState, p: Palette) -> PagerView<'a, M> {
    PagerView::new(state, p)
}

/// Builder for the pager footer; convert with `Element::from`.
pub struct PagerView<'a, M> {
    state: PagerState,
    p: Palette,
    on_page: Option<fn(usize) -> M>,
    on_page_size: Option<fn(usize) -> M>,
    page_sizes: &'a [usize],
    chrome: bool,
    always_show: bool,
}

impl<'a, M: Clone + 'a> PagerView<'a, M> {
    pub fn new(state: &PagerState, p: Palette) -> Self {
        Self {
            state: *state,
            p,
            on_page: None,
            on_page_size: None,
            page_sizes: &[],
            chrome: true,
            always_show: false,
        }
    }

    /// Message for a zero-based target page. Without it the buttons are disabled.
    pub fn on_page(mut self, on_page: fn(usize) -> M) -> Self {
        self.on_page = Some(on_page);
        self
    }

    /// Message for a newly picked page size; the size picker needs this and [`Self::page_sizes`].
    pub fn on_page_size(mut self, on_page_size: fn(usize) -> M) -> Self {
        self.on_page_size = Some(on_page_size);
        self
    }

    pub fn page_sizes(mut self, sizes: &'a [usize]) -> Self {
        self.page_sizes = sizes;
        self
    }

    /// Drops the header-tinted footer and top rule, for use outside a bordered container.
    pub fn bare(mut self) -> Self {
        self.chrome = false;
        self
    }

    /// Keeps the pager visible when everything fits on one page.
    pub fn always_show(mut self, always: bool) -> Self {
        self.always_show = always;
        self
    }

    fn has_size_picker(&self) -> bool {
        self.on_page_size.is_some() && !self.page_sizes.is_empty()
    }

    fn is_hidden(&self) -> bool {
        self.state.is_single_page() && !self.always_show
    }

    fn nav(
        &self,
        content: Element<'a, M>,
        target: usize,
        enabled: bool,
        selected: bool,
    ) -> Element<'a, M> {
        let message = self
            .on_page
            .filter(|_| enabled)
            .map(|on_page| on_page(target));
        focus_button(self.p, content)
            .padding(BUTTON_PADDING)
            .ring_radius(BUTTON_RADIUS)
            .on_press_maybe(message)
            .style(self.p.row_button(selected))
            .into()
    }

    fn icon_nav(
        &self,
        glyph: &'a str,
        label: &'a str,
        target: usize,
        enabled: bool,
    ) -> Element<'a, M> {
        let button = self.nav(text(glyph).size(13).into(), target, enabled, false);
        Tooltip::new(button, label)
            .position(Position::Top)
            .view(self.p)
    }

    fn build(self) -> Element<'a, M> {
        if self.is_hidden() {
            return space().height(0).into();
        }
        let p = self.p;
        let state = self.state;
        let last = state.page_count() - 1;

        let mut buttons = row![
            self.icon_nav("\u{00AB}", "First page", 0, state.can_prev()),
            self.icon_nav(
                "\u{2039}",
                "Previous page",
                state.page().saturating_sub(1),
                state.can_prev()
            ),
        ]
        .spacing(2)
        .align_y(Alignment::Center);
        for item in state.items() {
            buttons = buttons.push(match item {
                PageItem::Page(page) => self.nav(
                    text(group_thousands(page + 1)).size(13).into(),
                    page,
                    true,
                    page == state.page(),
                ),
                PageItem::Gap => container(text("\u{2026}").size(13).color(p.text_muted))
                    .padding(BUTTON_PADDING)
                    .into(),
            });
        }
        buttons = buttons
            .push(self.icon_nav("\u{203A}", "Next page", state.page() + 1, state.can_next()))
            .push(self.icon_nav("\u{00BB}", "Last page", last, state.can_next()));

        let mut footer = row![
            text(state.label()).size(12).color(p.text_secondary),
            space().width(Length::Fill),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        if let (true, Some(on_page_size)) = (self.has_size_picker(), self.on_page_size) {
            footer = footer.push(
                pick_list(self.page_sizes, Some(state.page_size()), move |size| {
                    on_page_size(size)
                })
                .text_size(12)
                .padding([3, 8])
                .style(p.pick_list())
                .menu_style(p.menu()),
            );
        }
        let footer = footer.push(buttons);

        if !self.chrome {
            return footer.width(Length::Fill).into();
        }
        column![
            container(space().height(1))
                .width(Length::Fill)
                .style(p.pager_divider()),
            container(footer)
                .padding([6, 10])
                .width(Length::Fill)
                .style(p.table_header()),
        ]
        .into()
    }
}

impl<'a, M: Clone + 'a> From<PagerView<'a, M>> for Element<'a, M> {
    fn from(view: PagerView<'a, M>) -> Self {
        view.build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(page_size: usize, total: usize) -> PagerState {
        let mut state = PagerState::new(page_size);
        state.set_total(total);
        state
    }

    fn pages(items: &[PageItem]) -> String {
        items
            .iter()
            .map(|item| match item {
                PageItem::Page(page) => (page + 1).to_string(),
                PageItem::Gap => "..".to_owned(),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn page_count_is_at_least_one_and_rounds_up() {
        let counts: Vec<usize> = [0, 1, 25, 26, 1000]
            .map(|total| state(25, total).page_count())
            .into();
        assert_eq!(counts, vec![1, 1, 1, 2, 40]);
    }

    #[test]
    fn range_covers_each_page_including_the_partial_last() {
        let mut s = state(25, 60);
        assert_eq!(s.range(), (0, 25));
        s.next();
        assert_eq!((s.offset(), s.range()), (25, (25, 50)));
        s.next();
        assert_eq!(s.range(), (50, 60));
        assert_eq!(state(25, 0).range(), (0, 0));
    }

    #[test]
    fn set_total_clamps_the_page_when_the_list_shrinks() {
        let mut s = state(25, 100);
        s.go_to(3);
        s.set_total(60);
        assert_eq!(s.page(), 2);
        s.set_total(0);
        assert_eq!((s.page(), s.range()), (0, (0, 0)));
        s.set_total(500);
        assert_eq!(s.page(), 0, "growing the list never moves the page");
    }

    #[test]
    fn go_to_clamps_and_reset_returns_to_the_first_page() {
        let mut s = state(25, 100);
        s.go_to(99);
        assert_eq!(s.page(), 3);
        s.reset();
        assert_eq!(s.page(), 0);
    }

    #[test]
    fn next_and_prev_stop_at_the_edges() {
        let mut s = state(25, 60);
        s.prev();
        assert_eq!(s.page(), 0);
        assert!(!s.can_prev() && s.can_next());
        s.next();
        s.next();
        s.next();
        assert_eq!(s.page(), 2);
        assert!(s.can_prev() && !s.can_next());
        let single = state(25, 10);
        assert!(!single.can_prev() && !single.can_next());
    }

    #[test]
    fn page_size_change_keeps_the_first_visible_row() {
        let mut s = state(25, 1000);
        s.go_to(3);
        s.set_page_size(50);
        assert_eq!((s.page(), s.offset()), (1, 50));
        s.set_page_size(0);
        assert_eq!(s.page_size(), 1);
    }

    #[test]
    fn labels_are_one_based_with_separators() {
        assert_eq!(state(25, 26).label(), "Showing 1-25 of 26");
        let mut s = state(25, 26);
        s.next();
        assert_eq!(s.label(), "Showing 26-26 of 26");
        assert_eq!(state(25, 0).label(), "No results");
        let mut big = state(25, 1000);
        big.go_to(1);
        assert_eq!(big.label(), "Showing 26-50 of 1,000");
    }

    #[test]
    fn thousands_are_grouped() {
        let grouped: Vec<String> = [0, 999, 1000, 12_345, 1_234_567]
            .map(group_thousands)
            .into();
        assert_eq!(grouped, ["0", "999", "1,000", "12,345", "1,234,567"]);
    }

    #[test]
    fn page_strip_collapses_with_ellipses() {
        let strip = |page, count| pages(&page_items(page, count));
        assert_eq!(strip(0, 1), "1");
        assert_eq!(strip(0, 4), "1 2 3 4");
        assert_eq!(strip(0, 7), "1 2 3 4 5 6 7");
        assert_eq!(strip(0, 40), "1 2 3 4 5 .. 40");
        assert_eq!(strip(1, 40), "1 2 3 4 5 .. 40");
        assert_eq!(strip(4, 40), "1 2 3 4 5 6 7 .. 40");
        assert_eq!(strip(5, 40), "1 .. 4 5 6 7 8 .. 40");
        assert_eq!(strip(19, 40), "1 .. 18 19 20 21 22 .. 40");
        assert_eq!(strip(38, 40), "1 .. 36 37 38 39 40");
        assert_eq!(strip(39, 40), "1 .. 36 37 38 39 40");
        assert_eq!(strip(3, 40), "1 2 3 4 5 6 .. 40");
    }

    #[test]
    fn page_strip_never_repeats_or_skips_a_page() {
        for count in 1..=30 {
            for page in 0..count {
                let items = page_items(page, count);
                let shown: Vec<usize> = items
                    .iter()
                    .filter_map(|item| match item {
                        PageItem::Page(page) => Some(*page),
                        PageItem::Gap => None,
                    })
                    .collect();
                assert!(shown.windows(2).all(|w| w[0] < w[1]), "{page}/{count}");
                assert!(
                    shown.contains(&page) && shown[0] == 0 && shown.last() == Some(&(count - 1))
                );
                // Every skipped run of pages is marked by one gap and is at least two pages long.
                let gaps = items.iter().filter(|i| **i == PageItem::Gap).count();
                let skips: Vec<usize> = shown
                    .windows(2)
                    .map(|w| w[1] - w[0] - 1)
                    .filter(|skipped| *skipped > 0)
                    .collect();
                assert_eq!(gaps, skips.len(), "{page}/{count}");
                assert!(skips.iter().all(|skipped| *skipped >= 2), "{page}/{count}");
            }
        }
    }

    #[test]
    fn views_build_at_both_edges_with_and_without_the_size_picker() {
        let p = Palette::default();
        let sizes = [25, 50, 100];
        let mut s = state(25, 1000);
        for page in [0, 1, 39] {
            s.go_to(page);
            let _: Element<'_, usize> = view(&s, p).on_page(|page| page).into();
            let _: Element<'_, usize> = view(&s, p)
                .on_page(|page| page)
                .on_page_size(|size| size)
                .page_sizes(&sizes)
                .into();
            let _: Element<'_, usize> = view(&s, p).on_page(|page| page).bare().into();
        }
    }

    #[test]
    fn single_page_hides_unless_always_shown() {
        let p = Palette::default();
        let fits = state(25, 25);
        assert!(view::<u8>(&fits, p).is_hidden());
        assert!(!view::<u8>(&fits, p).always_show(true).is_hidden());
        assert!(!view::<u8>(&state(25, 26), p).is_hidden());
        let _: Element<'_, u8> = view(&fits, p).always_show(true).into();
        let _: Element<'_, u8> = view(&state(25, 0), p).always_show(true).into();
    }

    #[test]
    fn size_picker_needs_sizes_and_a_message() {
        let p = Palette::default();
        let s = state(25, 100);
        assert!(!view::<usize>(&s, p).has_size_picker());
        assert!(!view::<usize>(&s, p).page_sizes(&[25]).has_size_picker());
        assert!(view::<usize>(&s, p)
            .page_sizes(&[25, 50])
            .on_page_size(|size| size)
            .has_size_picker());
    }
}
