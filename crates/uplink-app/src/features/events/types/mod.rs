//! Event types tab: enable and criticality per kind, plus the system-file watch lists.

mod model;
mod view;

use std::time::Duration;

use iced::{Element, Task};
use uplink_proto::events::{Criticality, EventKind, EventSettings, WatchList};

pub use self::model::{curated_paths, effective_rows, Draft, Row, TypeGroup};
use super::client::{EventsClient, Failure};
use crate::theme::Palette;

/// Pause after the last edit before the settings are sent.
const SAVE_DELAY: Duration = Duration::from_millis(600);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Load {
    Idle,
    Loading,
    Ready,
    /// Defaults are shown; nothing can be changed.
    ReadOnly(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Save {
    Idle,
    Pending,
    Saving,
    Saved,
    Failed(String),
    /// The service refused the change for lack of permission; the draft was
    /// put back to the stored settings.
    Denied,
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Result<EventSettings, Failure>),
    Toggle(EventKind, bool),
    Level(EventKind, Criticality),
    ResetKind(EventKind),
    ResetAll,
    Input(WatchList, String),
    Add(WatchList),
    Remove(WatchList, usize),
    Browse(WatchList, Browse),
    Picked(WatchList, Option<String>),
    Threshold(String),
    ResetThreshold,
    Flush(u64),
    Saved(u64, Result<EventSettings, Failure>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Browse {
    File,
    Folder,
}

#[derive(Debug)]
pub struct TypesState {
    pub(super) load: Load,
    pub(super) save: Save,
    pub(super) draft: Draft,
    /// The settings as the service last confirmed them.
    stored: EventSettings,
    revision: u64,
    pub(super) inputs: [String; 2],
    pub(super) input_errors: [Option<String>; 2],
    pub(super) threshold_input: String,
    pub(super) threshold_error: Option<String>,
}

impl Default for TypesState {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) fn slot(list: WatchList) -> usize {
    match list {
        WatchList::ExtraPaths => 0,
        WatchList::IgnorePaths => 1,
    }
}

impl TypesState {
    pub fn new() -> Self {
        Self {
            load: Load::Idle,
            save: Save::Idle,
            draft: Draft::default(),
            stored: EventSettings::default(),
            revision: 0,
            inputs: Default::default(),
            input_errors: Default::default(),
            threshold_input: Draft::default().threshold_mbps().to_string(),
            threshold_error: None,
        }
    }

    /// Loads the settings when the tab opens and they are not loaded yet.
    pub fn on_show(&mut self, client: &EventsClient) -> Task<Message> {
        if matches!(self.load, Load::Ready | Load::Loading) {
            return Task::none();
        }
        self.load = Load::Loading;
        Task::perform(client.clone().settings(), Message::Loaded)
    }

    pub fn update(&mut self, message: Message, client: &EventsClient) -> Task<Message> {
        match message {
            Message::Loaded(result) => {
                self.on_loaded(result);
                Task::none()
            }
            Message::Saved(revision, result) => {
                self.on_saved(revision, result);
                Task::none()
            }
            Message::Flush(revision) => self.flush(revision, client),
            Message::Input(list, text) => {
                self.inputs[slot(list)] = text;
                self.input_errors[slot(list)] = None;
                Task::none()
            }
            Message::Browse(list, mode) => {
                if self.editable() {
                    Task::perform(pick_path(mode), move |path| Message::Picked(list, path))
                } else {
                    Task::none()
                }
            }
            Message::Picked(list, Some(path)) => self.add_path(list, &path),
            Message::Picked(_, None) => Task::none(),
            Message::Threshold(text) => self.edit_threshold(text),
            edit => self.apply_edit(edit),
        }
    }

    pub fn view(&self, palette: Palette) -> Element<'_, Message> {
        view::tab(self, palette)
    }

    pub(super) fn editable(&self) -> bool {
        self.load == Load::Ready
    }

    fn on_loaded(&mut self, result: Result<EventSettings, Failure>) {
        // An edit made while loading would be lost by replacing the draft.
        if self.load != Load::Loading {
            return;
        }
        match result {
            Ok(settings) => {
                self.stored = settings.clone();
                self.draft = Draft::new(settings);
                self.load = Load::Ready;
            }
            Err(failure) => {
                self.draft = Draft::default();
                self.load = Load::ReadOnly(failure.message().to_owned());
            }
        }
        self.sync_threshold_input();
    }

    fn sync_threshold_input(&mut self) {
        self.threshold_input = self.draft.threshold_mbps().to_string();
        self.threshold_error = None;
    }

    fn edit_threshold(&mut self, text: String) -> Task<Message> {
        if !self.editable() {
            return Task::none();
        }
        let result = self.draft.set_threshold_text(&text);
        self.threshold_input = text;
        match result {
            Ok(()) => {
                self.threshold_error = None;
                self.changed()
            }
            Err(error) => {
                self.threshold_error = Some(error);
                Task::none()
            }
        }
    }

    fn on_saved(&mut self, revision: u64, result: Result<EventSettings, Failure>) {
        // A newer revision means edits were made while the request was in flight; they stay.
        if revision != self.revision {
            return;
        }
        self.save = match result {
            Ok(stored) => {
                self.stored = stored.clone();
                self.draft = Draft::new(stored);
                if self.threshold_error.is_none() {
                    self.sync_threshold_input();
                }
                Save::Saved
            }
            // Keeping the refused draft would show changes that are not in effect.
            Err(Failure::Denied(_)) => {
                self.draft = Draft::new(self.stored.clone());
                self.sync_threshold_input();
                Save::Denied
            }
            Err(failure) => Save::Failed(failure.message().to_owned()),
        };
    }

    fn apply_edit(&mut self, edit: Message) -> Task<Message> {
        if !self.editable() {
            return Task::none();
        }
        match edit {
            Message::Toggle(kind, enabled) => self.draft.set_enabled(&kind, enabled),
            Message::Level(kind, level) => self.draft.set_criticality(&kind, level),
            Message::ResetKind(kind) => self.draft.reset_kind(&kind),
            Message::ResetAll => {
                self.draft.reset_all();
                self.sync_threshold_input();
            }
            Message::ResetThreshold => {
                self.draft.reset_threshold();
                self.sync_threshold_input();
            }
            Message::Remove(list, index) => self.draft.remove_path(list, index),
            Message::Add(list) => {
                let text = std::mem::take(&mut self.inputs[slot(list)]);
                return self.add_path(list, &text);
            }
            _ => return Task::none(),
        }
        self.changed()
    }

    fn add_path(&mut self, list: WatchList, text: &str) -> Task<Message> {
        match self.draft.add_path(list, text) {
            Ok(()) => {
                self.input_errors[slot(list)] = None;
                self.changed()
            }
            Err(error) => {
                self.inputs[slot(list)] = text.to_owned();
                self.input_errors[slot(list)] = Some(error);
                Task::none()
            }
        }
    }

    /// Schedules a save; later edits supersede earlier schedules.
    fn changed(&mut self) -> Task<Message> {
        self.revision += 1;
        self.save = Save::Pending;
        let revision = self.revision;
        Task::perform(tokio::time::sleep(SAVE_DELAY), move |()| {
            Message::Flush(revision)
        })
    }

    fn flush(&mut self, revision: u64, client: &EventsClient) -> Task<Message> {
        if revision != self.revision || self.save != Save::Pending {
            return Task::none();
        }
        match self.draft.payload() {
            Ok(payload) => {
                self.save = Save::Saving;
                Task::perform(client.clone().set_settings(payload), move |result| {
                    Message::Saved(revision, result)
                })
            }
            Err(error) => {
                self.save = Save::Failed(model::error_message(&error));
                Task::none()
            }
        }
    }
}

async fn pick_path(mode: Browse) -> Option<String> {
    let dialog = rfd::AsyncFileDialog::new();
    let handle = match mode {
        Browse::File => dialog.set_title("Choose a file").pick_file().await,
        Browse::Folder => dialog.set_title("Choose a folder").pick_folder().await,
    }?;
    Some(handle.path().to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
    }

    fn state() -> TypesState {
        let mut state = TypesState::new();
        state.load = Load::Ready;
        state
    }

    #[test]
    fn a_failed_load_shows_read_only_defaults() {
        let mut state = TypesState::new();
        state.load = Load::Loading;
        state.on_loaded(Err(Failure::Unavailable("offline".into())));
        assert!(!state.editable());
        assert!(state.draft.all_default());
        assert!(matches!(state.load, Load::ReadOnly(_)));
    }

    #[test]
    fn edits_are_ignored_while_read_only() {
        let mut state = TypesState::new();
        state.load = Load::ReadOnly("x".into());
        let _ = state.apply_edit(Message::Toggle(EventKind::InstallAdded, false));
        assert_eq!(state.revision, 0);
    }

    #[test]
    fn only_the_latest_save_result_counts() {
        let mut state = state();
        state.revision = 3;
        state.save = Save::Saving;
        state.on_saved(2, Err(Failure::Failed("old".into())));
        assert_eq!(state.save, Save::Saving);
        state.on_saved(3, Err(Failure::Failed("agent said no".into())));
        assert_eq!(state.save, Save::Failed("agent said no".into()));
    }

    #[test]
    fn a_saved_reply_becomes_the_draft() {
        let mut state = state();
        state.revision = 1;
        state.save = Save::Saving;
        let mut stored = EventSettings::default();
        stored.network_throughput.threshold_mbps = 700;
        state.on_saved(1, Ok(stored));
        assert_eq!(state.save, Save::Saved);
        assert_eq!(state.draft.threshold_mbps(), 700);
        assert_eq!(state.threshold_input, "700");
    }

    #[test]
    fn a_denied_save_reverts_the_draft_to_the_stored_settings() {
        let mut state = TypesState::new();
        state.load = Load::Loading;
        let mut loaded = EventSettings::default();
        loaded.network_throughput.threshold_mbps = 600;
        state.on_loaded(Ok(loaded.clone()));

        state.draft.set_enabled(&EventKind::InstallAdded, false);
        state.draft.set_threshold_text("800").unwrap();
        state.threshold_input = "800".into();
        state.revision = 1;
        state.save = Save::Saving;
        state.on_saved(1, Err(Failure::Denied("needs elevation".into())));

        assert_eq!(state.save, Save::Denied);
        assert_eq!(state.draft.payload().unwrap(), loaded);
        assert_eq!(state.threshold_input, "600");
    }

    #[test]
    fn a_stale_saved_reply_keeps_local_edits() {
        let mut state = state();
        state.revision = 2;
        state.save = Save::Pending;
        let mut stored = EventSettings::default();
        stored.network_throughput.threshold_mbps = 700;
        state.on_saved(1, Ok(stored));
        assert_eq!(state.save, Save::Pending);
        assert_eq!(state.draft.threshold_mbps(), 500);
    }

    #[test]
    fn a_rejected_path_keeps_the_input_and_shows_the_error() {
        let mut state = state();
        let _ = state.add_path(WatchList::ExtraPaths, "relative/path");
        assert_eq!(state.inputs[0], "relative/path");
        assert!(state.input_errors[0].is_some());
        assert_eq!(state.revision, 0);
    }

    #[test]
    fn an_invalid_threshold_shows_an_error_and_schedules_no_save() {
        let mut state = state();
        for bad in ["0", "100001", "text"] {
            let _ = state.edit_threshold(bad.into());
            assert!(state.threshold_error.is_some(), "{bad}");
            assert_eq!(state.threshold_input, bad);
            assert_eq!(state.revision, 0);
            assert_eq!(state.draft.threshold_mbps(), 500);
        }
    }

    #[test]
    fn a_valid_threshold_is_saved_in_the_payload() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let mut state = state();
        let _ = state.edit_threshold("750".into());
        assert!(state.threshold_error.is_none());
        assert_eq!(state.revision, 1);
        assert_eq!(
            state
                .draft
                .payload()
                .unwrap()
                .network_throughput
                .threshold_mbps,
            750
        );
    }

    #[test]
    fn resetting_the_threshold_restores_the_default_and_clears_the_error() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let mut state = state();
        let _ = state.edit_threshold("750".into());
        let _ = state.edit_threshold("0".into());
        let _ = state.apply_edit(Message::ResetThreshold);
        assert_eq!(state.draft.threshold_mbps(), 500);
        assert_eq!(state.threshold_input, "500");
        assert!(state.threshold_error.is_none());
    }
}
