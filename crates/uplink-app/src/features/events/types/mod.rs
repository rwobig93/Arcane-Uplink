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
    Flush(u64),
    Saved(u64, Result<(), Failure>),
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
    revision: u64,
    pub(super) inputs: [String; 2],
    pub(super) input_errors: [Option<String>; 2],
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
            revision: 0,
            inputs: Default::default(),
            input_errors: Default::default(),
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
                self.draft = Draft::new(settings);
                self.load = Load::Ready;
            }
            Err(failure) => {
                self.draft = Draft::default();
                self.load = Load::ReadOnly(failure.message().to_owned());
            }
        }
    }

    fn on_saved(&mut self, revision: u64, result: Result<(), Failure>) {
        if revision != self.revision {
            return;
        }
        self.save = match result {
            Ok(()) => Save::Saved,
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
            Message::ResetAll => self.draft.reset_all(),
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
                self.save = Save::Failed(error.to_string());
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
    fn a_rejected_path_keeps_the_input_and_shows_the_error() {
        let mut state = state();
        let _ = state.add_path(WatchList::ExtraPaths, "relative/path");
        assert_eq!(state.inputs[0], "relative/path");
        assert!(state.input_errors[0].is_some());
        assert_eq!(state.revision, 0);
    }
}
