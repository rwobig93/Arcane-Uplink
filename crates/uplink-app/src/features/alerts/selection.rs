//! The ticked rows of the Active list. Only one page of alerts is loaded at a time, so a
//! selection is either a set of ids that survives page changes or "everything the filter
//! matches", which is never expanded into ids.

use std::collections::BTreeSet;

use uplink_proto::alerts::AlertFilter;

use crate::kit::pager::group_thousands;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Selection {
    ids: BTreeSet<i64>,
    all_matching: Option<AlertFilter>,
}

impl Selection {
    pub fn ids(&self) -> &BTreeSet<i64> {
        &self.ids
    }

    /// The filter whose every match is selected, when the whole result is selected.
    pub fn all_matching(&self) -> Option<&AlertFilter> {
        self.all_matching.as_ref()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.all_matching.is_none()
    }

    /// Whether `id` is ticked, which every row is while the whole result is selected.
    pub fn contains(&self, id: i64) -> bool {
        self.all_matching.is_some() || self.ids.contains(&id)
    }

    /// Ticks or unticks one row; a single-row change ends an all-matching selection.
    pub fn toggle(&mut self, id: i64, on: bool) {
        self.all_matching = None;
        if on {
            self.ids.insert(id);
        } else {
            self.ids.remove(&id);
        }
    }

    /// Ticks or unticks the rows of one page.
    pub fn set_page(&mut self, ids: impl IntoIterator<Item = i64>, on: bool) {
        self.all_matching = None;
        for id in ids {
            if on {
                self.ids.insert(id);
            } else {
                self.ids.remove(&id);
            }
        }
    }

    /// Selects every alert `filter` matches.
    pub fn select_matching(&mut self, filter: AlertFilter) {
        self.all_matching = Some(filter);
    }

    /// Drops the all-matching selection but keeps the ticked ids.
    pub fn clear_matching(&mut self) {
        self.all_matching = None;
    }

    pub fn clear(&mut self) {
        self.ids.clear();
        self.all_matching = None;
    }

    /// How many alerts the selection covers, given how many the filter matches.
    pub fn count(&self, matching_total: usize) -> usize {
        match self.all_matching {
            Some(_) => matching_total,
            None => self.ids.len(),
        }
    }
}

/// The row under the table header that offers to widen or clear the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Banner {
    /// The whole page is ticked and more alerts match than the page holds.
    PageSelected {
        rows: usize,
        total: usize,
    },
    AllMatching {
        total: usize,
    },
}

impl Banner {
    /// The banner for a selection, or `None` when there is nothing to offer.
    pub fn of(
        selection: &Selection,
        page_selected: bool,
        rows: usize,
        total: usize,
    ) -> Option<Self> {
        if selection.all_matching().is_some() {
            return Some(Self::AllMatching { total });
        }
        (page_selected && rows > 0 && total > rows).then_some(Self::PageSelected { rows, total })
    }

    pub fn text(self) -> String {
        match self {
            Self::PageSelected { rows, .. } => format!(
                "All {} alerts on this page are selected.",
                group_thousands(rows)
            ),
            Self::AllMatching { total } => format!(
                "All {} matching alerts are selected.",
                group_thousands(total)
            ),
        }
    }

    pub fn action_label(self) -> String {
        match self {
            Self::PageSelected { total, .. } => {
                format!("Select all {} matching alerts", group_thousands(total))
            }
            Self::AllMatching { .. } => "Clear selection".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matching() -> Selection {
        let mut selection = Selection::default();
        selection.select_matching(AlertFilter::default());
        selection
    }

    #[test]
    fn a_page_tick_adds_ids_and_a_single_tick_ends_the_all_matching_selection() {
        let mut selection = Selection::default();
        selection.set_page([1, 2, 3], true);
        selection.set_page([2], false);
        assert_eq!(selection.ids().iter().copied().collect::<Vec<_>>(), [1, 3]);

        selection.select_matching(AlertFilter::default());
        assert!(selection.contains(99));
        selection.toggle(1, true);
        assert!(selection.all_matching().is_none());
        assert!(!selection.contains(99));
    }

    #[test]
    fn clearing_the_matching_selection_keeps_the_ids() {
        let mut selection = Selection::default();
        selection.set_page([4], true);
        selection.select_matching(AlertFilter::default());
        selection.clear_matching();
        assert_eq!(selection.count(500), 1);
        selection.clear();
        assert!(selection.is_empty());
    }

    #[test]
    fn the_count_is_the_match_total_only_for_an_all_matching_selection() {
        assert_eq!(matching().count(2_000), 2_000);
        let mut ids = Selection::default();
        ids.set_page([1, 2], true);
        assert_eq!(ids.count(2_000), 2);
    }

    #[test]
    fn the_banner_texts_cover_page_all_matching_and_single_page() {
        let mut selection = Selection::default();
        selection.set_page(1..=25, true);
        let page = Banner::of(&selection, true, 25, 2_000).expect("banner");
        assert_eq!(page.text(), "All 25 alerts on this page are selected.");
        assert_eq!(page.action_label(), "Select all 2,000 matching alerts");

        let all = Banner::of(&matching(), true, 25, 2_000).expect("banner");
        assert_eq!(all.text(), "All 2,000 matching alerts are selected.");
        assert_eq!(all.action_label(), "Clear selection");

        assert_eq!(Banner::of(&selection, true, 25, 25), None, "single page");
        assert_eq!(Banner::of(&selection, false, 25, 2_000), None);
        assert_eq!(Banner::of(&Selection::default(), true, 0, 0), None);
    }
}
