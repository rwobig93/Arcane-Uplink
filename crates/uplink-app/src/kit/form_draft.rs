//! Draft state of a form that saves one value: the stored value, the edited copy, and where the
//! save stands.

/// Where the form stands, most pressing first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftStatus<'a, E> {
    /// A save request is in flight.
    Saving,
    /// The last save failed and the draft has not been saved since.
    Failed(&'a E),
    /// The draft differs from the stored value.
    Dirty,
    /// The draft equals the stored value.
    Clean,
}

#[derive(Debug, Clone)]
pub struct FormDraft<T, E> {
    saved: T,
    draft: T,
    saving: bool,
    error: Option<E>,
}

impl<T: Clone + PartialEq, E> FormDraft<T, E> {
    /// A clean form whose draft starts as a copy of the stored value.
    pub fn new(saved: T) -> Self {
        Self {
            draft: saved.clone(),
            saved,
            saving: false,
            error: None,
        }
    }

    pub fn saved(&self) -> &T {
        &self.saved
    }

    pub fn draft(&self) -> &T {
        &self.draft
    }

    pub fn draft_mut(&mut self) -> &mut T {
        &mut self.draft
    }

    pub fn is_dirty(&self) -> bool {
        self.draft != self.saved
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    pub fn error(&self) -> Option<&E> {
        self.error.as_ref()
    }

    /// Marks a save as in flight, clears the previous error and returns the value to send.
    pub fn begin_save(&mut self) -> T {
        self.saving = true;
        self.error = None;
        self.draft.clone()
    }

    /// Adopts the value the service stored. Edits made while the request was in flight stay in
    /// the draft, so the form is dirty afterwards when the user kept typing.
    pub fn on_saved(&mut self, stored: T) {
        self.saving = false;
        self.error = None;
        self.saved = stored;
    }

    /// Ends the in-flight save and keeps the draft so the user can retry.
    pub fn on_failed(&mut self, error: E) {
        self.saving = false;
        self.error = Some(error);
    }

    /// Drops the error shown for the last failed save, for when the user edits the draft.
    pub fn clear_error(&mut self) {
        self.error = None;
    }

    /// Drops the edits and any error; a save already in flight is unaffected.
    pub fn revert(&mut self) {
        self.draft = self.saved.clone();
        self.error = None;
    }

    pub fn status(&self) -> DraftStatus<'_, E> {
        if self.saving {
            DraftStatus::Saving
        } else if let Some(error) = &self.error {
            DraftStatus::Failed(error)
        } else if self.is_dirty() {
            DraftStatus::Dirty
        } else {
            DraftStatus::Clean
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Draft = FormDraft<String, &'static str>;

    fn edited(saved: &str, draft: &str) -> Draft {
        let mut form = Draft::new(saved.to_owned());
        *form.draft_mut() = draft.to_owned();
        form
    }

    #[test]
    fn a_new_form_is_clean() {
        let form = Draft::new("a".to_owned());
        assert_eq!(form.draft(), "a");
        assert_eq!(form.saved(), "a");
        assert!(!form.is_dirty());
        assert!(!form.is_saving());
        assert_eq!(form.status(), DraftStatus::Clean);
    }

    #[test]
    fn editing_makes_it_dirty_and_undoing_makes_it_clean() {
        let mut form = edited("a", "b");
        assert!(form.is_dirty());
        assert_eq!(form.status(), DraftStatus::Dirty);
        *form.draft_mut() = "a".to_owned();
        assert_eq!(form.status(), DraftStatus::Clean);
    }

    #[test]
    fn beginning_a_save_returns_the_draft_and_clears_the_error() {
        let mut form = edited("a", "b");
        form.on_failed("boom");
        assert_eq!(form.begin_save(), "b");
        assert!(form.is_saving());
        assert_eq!(form.error(), None);
        assert_eq!(form.status(), DraftStatus::Saving);
    }

    #[test]
    fn a_saved_value_is_adopted_and_the_form_is_clean() {
        let mut form = edited("a", "b");
        let sent = form.begin_save();
        form.on_saved(sent);
        assert_eq!(form.saved(), "b");
        assert!(!form.is_saving());
        assert_eq!(form.status(), DraftStatus::Clean);
    }

    #[test]
    fn edits_made_during_the_request_survive_the_save() {
        let mut form = edited("a", "b");
        let sent = form.begin_save();
        *form.draft_mut() = "c".to_owned();
        form.on_saved(sent);
        assert_eq!(form.saved(), "b");
        assert_eq!(form.draft(), "c");
        assert_eq!(form.status(), DraftStatus::Dirty);
    }

    #[test]
    fn the_stored_value_wins_over_what_was_sent() {
        let mut form = edited("a", "b");
        form.begin_save();
        form.on_saved("b-normalised".to_owned());
        assert_eq!(form.saved(), "b-normalised");
        assert_eq!(form.draft(), "b");
        assert!(form.is_dirty());
    }

    #[test]
    fn a_failed_save_keeps_the_draft_and_reports_the_error() {
        let mut form = edited("a", "b");
        form.begin_save();
        form.on_failed("denied");
        assert!(!form.is_saving());
        assert_eq!(form.draft(), "b");
        assert_eq!(form.saved(), "a");
        assert_eq!(form.status(), DraftStatus::Failed(&"denied"));
    }

    #[test]
    fn clearing_the_error_keeps_the_draft() {
        let mut form = edited("a", "b");
        form.on_failed("denied");
        form.clear_error();
        assert_eq!(form.error(), None);
        assert_eq!(form.draft(), "b");
        assert_eq!(form.status(), DraftStatus::Dirty);
    }

    #[test]
    fn reverting_drops_edits_and_the_error() {
        let mut form = edited("a", "b");
        form.on_failed("denied");
        form.revert();
        assert_eq!(form.draft(), "a");
        assert_eq!(form.error(), None);
        assert_eq!(form.status(), DraftStatus::Clean);
    }

    #[test]
    fn reverting_does_not_cancel_a_save_in_flight() {
        let mut form = edited("a", "b");
        form.begin_save();
        form.revert();
        assert!(form.is_saving());
        assert_eq!(form.status(), DraftStatus::Saving);
    }
}
