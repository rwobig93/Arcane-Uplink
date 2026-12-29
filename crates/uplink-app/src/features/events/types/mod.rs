//! Event types tab: enable and criticality per kind, plus the system-file watch lists and the
//! apps excluded per kind.

mod model;
mod view;

use std::collections::BTreeMap;
use std::time::Duration;

use iced::{Element, Task};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::events::{
    Criticality, EntityExclusion, EventKind, EventSettings, EventSettingsError,
    ThroughputDirection, WatchList, MAX_EXCLUSIONS,
};

pub use self::model::{
    curated_paths, effective_rows, pattern_problem, Draft, Row, TypeGroup, DIRECTIONS,
};
use self::model::{pattern_label, SavePlan};
use super::client::{EventsClient, Failure};
use crate::config::UiConfig;
use crate::features::settings::exclusion_patterns_supported;
use crate::kit::collapsible::UiStateToggle;
use crate::kit::toast::ToastOptions;
use crate::shell::ctx::AppCtx;
use crate::theme::Palette;

/// Pause after the last edit before the settings are sent.
const SAVE_DELAY: Duration = Duration::from_millis(600);

const SETTINGS_NOT_SAVED: &str = "Event types not saved";
const WATCH_NOT_SAVED: &str = "Watched paths and System file changed not saved";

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
}

/// What the calls of one save returned; a call that was not made is `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveOutcome {
    settings: Option<Result<EventSettings, Failure>>,
    watch: Option<Result<EventSettings, Failure>>,
}

/// A failed call, to be shown as a toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SaveFailure {
    pub(super) title: &'static str,
    pub(super) failure: Failure,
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
    Threshold(ThroughputDirection, String),
    ThresholdEnabled(ThroughputDirection, bool),
    ResetThreshold(ThroughputDirection),
    /// The whole event type filter query.
    Search(String),
    /// The ignore-system-processes switch of a first-seen network kind.
    IgnoreSystem(EventKind, bool),
    /// The X of the excluded app at this index of the kind's list.
    RemoveExclusion(EventKind, usize),
    /// The text of the pattern input of the exclusion at this index of the kind's rows.
    EditPattern(EventKind, usize, String),
    /// The Add pattern button of a kind's exclusions.
    AddExclusion(EventKind),
    /// A section chevron was pressed; the events screen persists the state.
    Section(UiStateToggle),
    /// Open every group section; the events screen persists the state.
    ExpandAll,
    /// Close every group section; the events screen persists the state.
    CollapseAll,
    Flush(u64),
    /// The settings read just before the save of this revision.
    Fetched(u64, Result<EventSettings, Failure>),
    /// The settings read again after the page was shown; the revision is the one it was asked at.
    Refreshed(u64, Result<EventSettings, Failure>),
    Saved(u64, SaveOutcome),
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
    /// The settings as the service last confirmed them; the draft's edits are relative to these.
    stored: EventSettings,
    /// The draft as it was sent by the save in flight.
    sent: Option<EventSettings>,
    revision: u64,
    pub(super) inputs: [String; 2],
    /// Open folder or file dialogs.
    browsing: u32,
    pub(super) input_errors: [Option<String>; 2],
    pub(super) thresholds: [ThresholdInput; 3],
    /// The event type filter; the view narrows the rows, the draft is untouched.
    search: String,
    /// What the user typed into the pattern input of each exclusion, by kind and entry key; a
    /// row without an entry shows its stored pattern.
    pattern_inputs: BTreeMap<(EventKind, String), PatternInput>,
    /// Rows added with Add pattern that hold no valid pattern yet, so are not in the draft.
    blank_rows: Vec<(EventKind, PatternInput)>,
    /// The service's refusal of a kind's last save, shown with its exclusions.
    refusals: BTreeMap<EventKind, String>,
    /// Whether the connected service understands exclusion patterns.
    pub(super) patterns_supported: bool,
}

/// The text field of one exclusion pattern.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PatternInput {
    pub(super) text: String,
    pub(super) error: Option<String>,
}

/// The text field of one throughput direction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ThresholdInput {
    pub(super) text: String,
    pub(super) error: Option<String>,
}

pub(super) fn direction_slot(direction: ThroughputDirection) -> usize {
    match direction {
        ThroughputDirection::Combined => 0,
        ThroughputDirection::Inbound => 1,
        ThroughputDirection::Outbound => 2,
    }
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
        let mut state = Self {
            load: Load::Idle,
            save: Save::Idle,
            draft: Draft::default(),
            stored: EventSettings::default(),
            sent: None,
            revision: 0,
            inputs: Default::default(),
            browsing: 0,
            input_errors: Default::default(),
            thresholds: Default::default(),
            search: String::new(),
            pattern_inputs: BTreeMap::new(),
            blank_rows: Vec::new(),
            refusals: BTreeMap::new(),
            patterns_supported: false,
        };
        state.sync_threshold_input();
        state
    }

    /// Loads the settings when the tab is shown or the service reconnects; a loaded page is read
    /// again only when it holds no unsaved edit.
    pub fn on_show(&mut self, client: &EventsClient) -> Task<Message> {
        match self.load {
            Load::Loading => Task::none(),
            Load::Ready if self.has_unsaved() => Task::none(),
            Load::Ready => {
                let revision = self.revision;
                Task::perform(client.clone().settings(), move |result| {
                    Message::Refreshed(revision, result)
                })
            }
            Load::Idle | Load::ReadOnly(_) => {
                self.load = Load::Loading;
                Task::perform(client.clone().settings(), Message::Loaded)
            }
        }
    }

    /// Whether edits are unsaved or a folder or file dialog is open.
    pub(super) fn blocks_restart(&self) -> bool {
        self.browsing > 0 || self.has_unsaved() || self.inputs.iter().any(|i| !i.is_empty())
    }

    fn has_unsaved(&self) -> bool {
        matches!(self.save, Save::Pending | Save::Saving)
            || *self.draft.settings() != self.stored
            || self.blank_rows.iter().any(|(_, row)| !row.text.is_empty())
            || self.pattern_inputs.values().any(|row| row.error.is_some())
            || self.thresholds.iter().any(|input| input.error.is_some())
    }

    /// Takes `fresh` as the stored settings, keeping the user's edits on top of it.
    fn rebase(&mut self, fresh: EventSettings) {
        if !self.has_unsaved() {
            self.clear_pattern_state();
        }
        self.draft.rebase(&self.stored, &fresh);
        self.stored = fresh;
        self.sync_valid_thresholds();
    }

    fn sync_valid_thresholds(&mut self) {
        for direction in DIRECTIONS {
            if self.thresholds[direction_slot(direction)].error.is_none() {
                self.sync_direction_input(direction);
            }
        }
    }

    fn on_refreshed(&mut self, revision: u64, result: Result<EventSettings, Failure>) {
        // A save started since the read was asked for brings newer settings itself.
        if self.load != Load::Ready || revision != self.revision || self.save == Save::Saving {
            return;
        }
        if let Ok(fresh) = result {
            self.rebase(fresh);
        }
    }

    /// An exclusion was stored from outside this page. The draft takes `stored` around its
    /// own edits; a pending edit also gains the exclusion and is saved again.
    pub fn on_external_exclusion(
        &mut self,
        stored: EventSettings,
        kind: &EventKind,
        entry: EntityExclusion,
    ) -> Task<Message> {
        match self.load {
            Load::Ready => {}
            // A load already in flight may predate the change, so it is dropped.
            _ => {
                self.load = Load::Idle;
                return Task::none();
            }
        }
        let pending = !matches!(self.save, Save::Idle | Save::Saved);
        self.rebase(stored);
        if !pending {
            return Task::none();
        }
        self.draft.add_exclusion(kind, entry);
        self.changed()
    }

    pub fn update(
        &mut self,
        message: Message,
        client: &EventsClient,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        self.patterns_supported = matches!(
            &ctx.connection,
            ConnectionStatus::Connected { agent_version, .. }
                if exclusion_patterns_supported(agent_version)
        );
        match message {
            Message::Loaded(result) => {
                self.on_loaded(result);
                Task::none()
            }
            Message::Saved(revision, outcome) => {
                for SaveFailure { title, failure } in self.on_saved(revision, outcome) {
                    ctx.toast_failure(title, &failure);
                }
                // A flush that came due while this save was in flight was held back.
                if self.save == Save::Pending {
                    self.schedule_flush()
                } else {
                    Task::none()
                }
            }
            Message::Flush(revision) => self.flush(revision, client),
            Message::Fetched(revision, result) => self.on_fetched(revision, result, client, ctx),
            Message::Refreshed(revision, result) => {
                self.on_refreshed(revision, result);
                Task::none()
            }
            Message::Input(list, text) => {
                self.inputs[slot(list)] = text;
                self.input_errors[slot(list)] = None;
                Task::none()
            }
            Message::Browse(list, mode) => {
                if self.editable() {
                    self.browsing += 1;
                    Task::perform(pick_path(mode), move |path| Message::Picked(list, path))
                } else {
                    Task::none()
                }
            }
            Message::Picked(list, path) => {
                self.browsing = self.browsing.saturating_sub(1);
                path.map_or_else(Task::none, |path| self.add_path(list, &path))
            }
            Message::Threshold(direction, text) => self.edit_threshold(direction, text),
            Message::ThresholdEnabled(direction, enabled) => {
                self.set_direction_enabled(direction, enabled)
            }
            Message::Search(query) => {
                self.search = query;
                Task::none()
            }
            Message::EditPattern(kind, index, text) => self.edit_pattern(kind, index, text),
            Message::AddExclusion(kind) => self.add_blank_row(kind),
            // Persisted by the events screen, which owns the UI state.
            Message::Section(_) | Message::ExpandAll | Message::CollapseAll => Task::none(),
            edit => self.apply_edit(edit),
        }
    }

    pub fn view<'a>(&'a self, palette: Palette, config: &UiConfig) -> Element<'a, Message> {
        view::tab(self, palette, config)
    }

    pub(super) fn editable(&self) -> bool {
        self.load == Load::Ready
    }

    /// Whether the exclusion patterns can be edited and added: the page is loaded and the
    /// service understands them.
    pub(super) fn patterns_editable(&self) -> bool {
        self.editable() && self.patterns_supported
    }

    /// The text and error of the pattern input of `entry`.
    pub(super) fn pattern_input(&self, kind: &EventKind, entry: &EntityExclusion) -> PatternInput {
        self.pattern_inputs
            .get(&(kind.clone(), entry.key.clone()))
            .cloned()
            .unwrap_or_else(|| PatternInput {
                text: entry.pattern.clone().unwrap_or_default(),
                error: None,
            })
    }

    /// The rows added to `kind` that hold no valid pattern yet, in order.
    pub(super) fn blank_rows_of<'a>(
        &'a self,
        kind: &'a EventKind,
    ) -> impl Iterator<Item = &'a PatternInput> {
        self.blank_rows
            .iter()
            .filter(move |(row_kind, _)| row_kind == kind)
            .map(|(_, input)| input)
    }

    /// The service's refusal of the last save of `kind`'s exclusions.
    pub(super) fn refusal(&self, kind: &EventKind) -> Option<&str> {
        self.refusals.get(kind).map(String::as_str)
    }

    fn clear_system_file_inputs(&mut self) {
        self.pattern_inputs
            .retain(|(kind, _), _| *kind != EventKind::SystemFileChanged);
    }

    fn clear_pattern_state(&mut self) {
        self.pattern_inputs.clear();
        self.blank_rows.clear();
        self.refusals.clear();
    }

    fn edit_pattern(&mut self, kind: EventKind, index: usize, text: String) -> Task<Message> {
        if !self.patterns_editable() {
            return Task::none();
        }
        self.refusals.remove(&kind);
        let stored_rows = self.draft.exclusions(&kind).len();
        if index >= stored_rows {
            return self.edit_blank_row(kind, index - stored_rows, text);
        }
        let Some(entry) = self.draft.exclusions(&kind).get(index).cloned() else {
            return Task::none();
        };
        // A legacy entry matches by key until a pattern is entered, so clearing the input
        // is not an error for it.
        let error = if text.is_empty() && entry.pattern.is_none() {
            None
        } else {
            pattern_problem(self.draft.exclusions(&kind), Some(&entry.key), &text)
        };
        let usable = error.is_none() && !text.is_empty();
        self.pattern_inputs.insert(
            (kind.clone(), entry.key.clone()),
            PatternInput {
                text: text.clone(),
                error,
            },
        );
        // An invalid or empty text stays in the input only; the draft keeps the last usable
        // pattern, so it is never sent.
        if usable && self.draft.set_pattern(&kind, &entry.key, &text) {
            return self.changed();
        }
        Task::none()
    }

    fn edit_blank_row(&mut self, kind: EventKind, nth: usize, text: String) -> Task<Message> {
        let Some(at) = self
            .blank_rows
            .iter()
            .enumerate()
            .filter(|(_, (row_kind, _))| *row_kind == kind)
            .map(|(at, _)| at)
            .nth(nth)
        else {
            return Task::none();
        };
        let error = if text.is_empty() {
            None
        } else {
            pattern_problem(self.draft.exclusions(&kind), None, &text)
        };
        if error.is_some() || text.is_empty() {
            self.blank_rows[at].1 = PatternInput { text, error };
            return Task::none();
        }
        self.blank_rows.remove(at);
        let key = self.draft.exclusions(&kind).fresh_pattern_key(&text);
        let entry = EntityExclusion::new(key.clone(), pattern_label(&text), None)
            .with_pattern(text.clone());
        self.draft.add_exclusion(&kind, entry);
        self.pattern_inputs
            .insert((kind, key), PatternInput { text, error: None });
        self.changed()
    }

    /// Appends an empty row; nothing is saved until it holds a valid pattern.
    fn add_blank_row(&mut self, kind: EventKind) -> Task<Message> {
        if !self.patterns_editable() {
            return Task::none();
        }
        let rows = self.draft.exclusions(&kind).len() + self.blank_rows_of(&kind).count();
        if rows >= MAX_EXCLUSIONS || self.blank_rows_of(&kind).any(|row| row.text.is_empty()) {
            return Task::none();
        }
        self.refusals.remove(&kind);
        self.blank_rows.push((kind, PatternInput::default()));
        Task::none()
    }

    /// Removes the row at `index` of `kind`'s rows, a stored exclusion or an unsaved blank row.
    fn remove_row(&mut self, kind: &EventKind, index: usize) -> Task<Message> {
        self.refusals.remove(kind);
        let stored_rows = self.draft.exclusions(kind).len();
        if index >= stored_rows {
            let at = self
                .blank_rows
                .iter()
                .enumerate()
                .filter(|(_, (row_kind, _))| row_kind == kind)
                .map(|(at, _)| at)
                .nth(index - stored_rows);
            if let Some(at) = at {
                self.blank_rows.remove(at);
            }
            return Task::none();
        }
        if let Some(entry) = self.draft.exclusions(kind).get(index) {
            self.pattern_inputs
                .remove(&(kind.clone(), entry.key.clone()));
        }
        self.draft.remove_exclusion(kind, index);
        self.changed()
    }

    fn on_loaded(&mut self, result: Result<EventSettings, Failure>) {
        // An edit made while loading would be lost by replacing the draft.
        if self.load != Load::Loading {
            return;
        }
        self.clear_pattern_state();
        match result {
            Ok(settings) => {
                self.stored = settings.clone();
                self.draft = Draft::new(settings);
                self.load = Load::Ready;
            }
            Err(failure) => {
                self.draft = Draft::default();
                self.load = Load::ReadOnly(failure.message());
            }
        }
        self.sync_threshold_input();
    }

    fn sync_threshold_input(&mut self) {
        for direction in DIRECTIONS {
            self.sync_direction_input(direction);
        }
    }

    fn sync_direction_input(&mut self, direction: ThroughputDirection) {
        self.thresholds[direction_slot(direction)] = ThresholdInput {
            text: self.draft.threshold_mbps(direction).to_string(),
            error: None,
        };
    }

    fn edit_threshold(&mut self, direction: ThroughputDirection, text: String) -> Task<Message> {
        if !self.editable() {
            return Task::none();
        }
        let result = self.draft.set_threshold_text(direction, &text);
        let input = &mut self.thresholds[direction_slot(direction)];
        input.text = text;
        match result {
            Ok(()) => {
                input.error = None;
                self.changed()
            }
            // The draft keeps its last valid value, so the typo is never saved.
            Err(error) => {
                input.error = Some(error);
                Task::none()
            }
        }
    }

    fn set_direction_enabled(
        &mut self,
        direction: ThroughputDirection,
        enabled: bool,
    ) -> Task<Message> {
        if !self.editable() {
            return Task::none();
        }
        // A disabled direction may hold unparsed text; enabling it needs a valid threshold.
        if enabled && self.thresholds[direction_slot(direction)].error.is_some() {
            return Task::none();
        }
        self.draft.set_direction_enabled(direction, enabled);
        self.changed()
    }

    /// Applies the replies of one save and returns the failures to report.
    fn on_saved(&mut self, revision: u64, outcome: SaveOutcome) -> Vec<SaveFailure> {
        let mut failures = Vec::new();
        let (mut denied_settings, mut denied_watch) = (false, false);
        for (result, title, denied) in [
            (outcome.settings, SETTINGS_NOT_SAVED, &mut denied_settings),
            (outcome.watch, WATCH_NOT_SAVED, &mut denied_watch),
        ] {
            match result {
                Some(Ok(stored)) => self.stored = stored,
                Some(Err(failure)) => {
                    *denied = failure.is_denied();
                    failures.push(SaveFailure { title, failure });
                }
                None => {}
            }
        }
        let sent = self.sent.take();
        // A newer revision means edits were made while the request was in flight; they stay.
        if revision != self.revision {
            if let Some(sent) = sent.filter(|_| failures.is_empty()) {
                self.draft.rebase(&sent, &self.stored);
                self.sync_valid_thresholds();
            }
            return failures;
        }
        if failures.is_empty() {
            self.draft = Draft::new(self.stored.clone());
            self.sync_valid_thresholds();
            self.save = Save::Saved;
            return failures;
        }
        self.save = Save::Idle;
        // A refusal of the content shows against the kinds whose exclusions differ from the
        // stored ones, since the service does not say which row it means.
        if let Some(refusal) = failures.iter().find_map(|f| match &f.failure {
            Failure::Rejected { .. } => Some(f.failure.message()),
            _ => None,
        }) {
            for kind in EventKind::known() {
                if self.draft.exclusions(&kind) != self.stored.exclusions_for(&kind) {
                    self.refusals.insert(kind, refusal.clone());
                }
            }
        }
        // Keeping a refused change in the draft would show it as if it were in effect.
        if denied_settings {
            self.draft = Draft::new(self.stored.clone());
            self.pattern_inputs.clear();
            self.sync_threshold_input();
        } else if denied_watch {
            self.draft.revert_watch_to(&self.stored);
            self.clear_system_file_inputs();
        }
        failures
    }

    fn apply_edit(&mut self, edit: Message) -> Task<Message> {
        if !self.editable() {
            return Task::none();
        }
        match edit {
            Message::Toggle(kind, enabled) => self.draft.set_enabled(&kind, enabled),
            // The selected level stays pressable; pressing it again changes nothing.
            Message::Level(kind, level)
                if self.draft.settings().effective(&kind).criticality == level =>
            {
                return Task::none()
            }
            Message::Level(kind, level) => self.draft.set_criticality(&kind, level),
            Message::IgnoreSystem(kind, ignore) => self.draft.set_ignore_system(&kind, ignore),
            Message::RemoveExclusion(kind, index) => return self.remove_row(&kind, index),
            Message::ResetKind(kind) => self.draft.reset_kind(&kind),
            Message::ResetAll => {
                self.draft.reset_all();
                self.sync_threshold_input();
            }
            Message::ResetThreshold(direction) => {
                self.draft.reset_direction(direction);
                self.sync_direction_input(direction);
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
        self.schedule_flush()
    }

    fn schedule_flush(&self) -> Task<Message> {
        let revision = self.revision;
        Task::perform(tokio::time::sleep(SAVE_DELAY), move |()| {
            Message::Flush(revision)
        })
    }

    /// Reads the settings again first, so the save cannot undo a change made elsewhere.
    fn flush(&mut self, revision: u64, client: &EventsClient) -> Task<Message> {
        if revision != self.revision || self.save != Save::Pending || self.sent.is_some() {
            return Task::none();
        }
        self.save = Save::Saving;
        Task::perform(client.clone().settings(), move |result| {
            Message::Fetched(revision, result)
        })
    }

    fn on_fetched(
        &mut self,
        revision: u64,
        result: Result<EventSettings, Failure>,
        client: &EventsClient,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        if revision != self.revision || self.save != Save::Saving {
            return Task::none();
        }
        match result.map(|fresh| self.plan_save(fresh)) {
            Ok(Ok(Some(plan))) => {
                return Task::perform(save(client.clone(), plan), move |outcome| {
                    Message::Saved(revision, outcome)
                })
            }
            Ok(Ok(None)) => {}
            Ok(Err(error)) => {
                ctx.toast(
                    ToastOptions::error(model::error_message(&error)).title(SETTINGS_NOT_SAVED),
                );
            }
            Err(failure) => {
                ctx.toast_failure(SETTINGS_NOT_SAVED, &failure);
            }
        }
        self.save = Save::Idle;
        Task::none()
    }

    /// Merges the edits into `fresh` and returns the calls that would store them.
    fn plan_save(&mut self, fresh: EventSettings) -> Result<Option<SavePlan>, EventSettingsError> {
        self.rebase(fresh);
        let plan = self.draft.plan(&self.stored)?;
        if plan.is_empty() {
            return Ok(None);
        }
        self.sent = Some(self.draft.settings().clone());
        Ok(Some(plan))
    }
}

/// Sends the settings first, then the administrator-only watch change.
async fn save(client: EventsClient, plan: SavePlan) -> SaveOutcome {
    let mut outcome = SaveOutcome::default();
    if let Some(settings) = plan.settings {
        let result = client.clone().set_settings(settings).await;
        let unavailable = matches!(&result, Err(failure) if failure.is_unavailable());
        outcome.settings = Some(result);
        if unavailable {
            return outcome;
        }
    }
    if let Some(guard) = plan.watch {
        outcome.watch = Some(client.set_watch_paths(guard).await);
    }
    outcome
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
    use uplink_proto::events::{DirectionWatch, KindSetting};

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
        state.on_loaded(Err(Failure::NotConnected));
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
        state.on_saved(2, settings_reply(Err(Failure::Failed("old".into()))));
        assert_eq!(state.save, Save::Saving);
        let failures = state.on_saved(
            3,
            settings_reply(Err(Failure::rejected("BadRequest", "agent said no"))),
        );
        assert_eq!(state.save, Save::Idle);
        assert_eq!(
            failures,
            [SaveFailure {
                title: SETTINGS_NOT_SAVED,
                failure: Failure::rejected("BadRequest", "agent said no"),
            }]
        );
    }

    #[test]
    fn the_ignore_system_switch_edits_the_draft_and_reset_kind_restores_it() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkServiceFirstSeen;
        let mut read_only = TypesState::new();
        read_only.load = Load::ReadOnly("x".into());
        let _ = read_only.apply_edit(Message::IgnoreSystem(kind.clone(), false));
        assert!(read_only.draft.ignores_system(&kind));

        let mut state = state();
        let _ = state.apply_edit(Message::IgnoreSystem(kind.clone(), false));
        assert_eq!(state.revision, 1);
        assert!(!state.draft.ignores_system(&kind));
        assert!(state.draft.ignores_system(&EventKind::NetworkFirstSeen));
        let _ = state.apply_edit(Message::ResetKind(kind.clone()));
        assert!(state.draft.ignores_system(&kind));
    }

    fn loaded_with_exclusions() -> (TypesState, EventSettings) {
        let stored = EventSettings::default()
            .with_exclusion(
                &EventKind::NetworkThroughput,
                uplink_proto::events::EntityExclusion::new("app-1", "one.exe", None),
            )
            .with_exclusion(
                &EventKind::NetworkThroughput,
                uplink_proto::events::EntityExclusion::new("app-2", "two.exe", None),
            );
        let mut state = TypesState::new();
        state.load = Load::Loading;
        state.on_loaded(Ok(stored.clone()));
        (state, stored)
    }

    #[test]
    fn removing_an_exclusion_schedules_a_save_of_the_shorter_list() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkThroughput;
        let (mut state, stored) = loaded_with_exclusions();
        let _ = state.apply_edit(Message::RemoveExclusion(kind.clone(), 5));
        assert_eq!(state.revision, 0, "a stale index changes nothing");

        let _ = state.apply_edit(Message::RemoveExclusion(kind.clone(), 0));
        assert_eq!(state.revision, 1);
        assert_eq!(state.save, Save::Pending);
        let plan = state.draft.plan(&stored).unwrap();
        let settings = plan.settings.expect("a SetSettings call");
        assert!(!settings.is_excluded(&kind, "app-1"));
        assert!(settings.is_excluded(&kind, "app-2"));
        assert!(plan.watch.is_none());
    }

    #[test]
    fn a_denied_exclusion_removal_puts_the_app_back() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkThroughput;
        let (mut state, stored) = loaded_with_exclusions();
        let _ = state.apply_edit(Message::RemoveExclusion(kind.clone(), 1));
        state.save = Save::Saving;
        let failures = state.on_saved(state.revision, settings_reply(Err(Failure::Denied)));
        assert_eq!(failures.len(), 1);
        assert_eq!(state.draft.exclusions(&kind), stored.exclusions_for(&kind));
    }

    #[test]
    fn edits_while_read_only_leave_the_exclusions_alone() {
        let (mut state, stored) = loaded_with_exclusions();
        state.load = Load::ReadOnly("x".into());
        let _ = state.apply_edit(Message::RemoveExclusion(EventKind::NetworkThroughput, 0));
        assert_eq!(state.draft.settings(), &stored);
        assert_eq!(state.revision, 0);
    }

    #[test]
    fn a_save_keeps_the_excluded_mode_changed_in_settings() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let (mut state, stored) = loaded_with_exclusions();
        let _ = state.apply_edit(Message::Toggle(EventKind::InstallAdded, false));
        state.save = Save::Saving;
        let fresh = EventSettings {
            excluded_mode: uplink_proto::events::ExcludedMode::Ignore,
            ..stored
        };
        let plan = state.plan_save(fresh.clone()).unwrap().expect("a save");
        let sent = plan.settings.expect("a SetSettings call");
        assert_eq!(sent.excluded_mode, fresh.excluded_mode);
        assert!(!sent.effective(&EventKind::InstallAdded).enabled);
    }

    #[test]
    fn a_value_put_back_while_saving_is_saved_again() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::InstallAdded;
        let (mut state, stored) = loaded_with_exclusions();
        let _ = state.apply_edit(Message::Toggle(kind.clone(), false));
        let first = state.revision;
        state.save = Save::Saving;
        let plan = state.plan_save(stored.clone()).unwrap().expect("a save");
        let _ = state.apply_edit(Message::Toggle(kind.clone(), true));
        state.on_saved(first, settings_reply(Ok(plan.settings.unwrap())));
        assert_eq!(state.save, Save::Pending);
        assert!(state.draft.settings().effective(&kind).enabled);
        assert!(!state.stored.effective(&kind).enabled);
    }

    #[test]
    fn a_refresh_replaces_a_clean_page_and_keeps_an_unsaved_edit() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkThroughput;
        let (mut state, stored) = loaded_with_exclusions();
        let (next, _) = external_stored(&kind, &stored);
        state.on_refreshed(0, Ok(next.clone()));
        assert_eq!(state.draft.settings(), &next);

        let _ = state.apply_edit(Message::Toggle(EventKind::InstallAdded, false));
        let _ = state.apply_edit(Message::Level(EventKind::InstallAdded, Criticality::Alert));
        state.on_refreshed(state.revision, Ok(stored));
        let draft = state.draft.settings();
        assert!(!draft.effective(&EventKind::InstallAdded).enabled);
        assert!(!draft.is_excluded(&kind, "app-3"));
    }

    #[test]
    fn pressing_the_selected_level_saves_nothing() {
        let mut state = state();
        let kind = EventKind::InstallAdded;
        let level = state.draft.settings().effective(&kind).criticality;
        let _ = state.apply_edit(Message::Level(kind, level));
        assert_eq!(state.revision, 0);
        assert!(state.draft.all_default());
    }

    fn external_stored(
        kind: &EventKind,
        stored: &EventSettings,
    ) -> (EventSettings, EntityExclusion) {
        let entry = EntityExclusion::new("app-3", "three.exe", None);
        (stored.with_exclusion(kind, entry.clone()), entry)
    }

    #[test]
    fn an_external_exclusion_replaces_a_clean_draft() {
        let kind = EventKind::NetworkThroughput;
        let (mut state, stored) = loaded_with_exclusions();
        let (next, entry) = external_stored(&kind, &stored);
        let _ = state.on_external_exclusion(next.clone(), &kind, entry);
        assert_eq!(state.draft.settings(), &next);
        assert_eq!(state.stored, next);
        assert_eq!(state.revision, 0);
    }

    #[test]
    fn an_external_exclusion_keeps_a_pending_edit_and_saves_both() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkThroughput;
        let (mut state, stored) = loaded_with_exclusions();
        let _ = state.apply_edit(Message::Toggle(EventKind::InstallAdded, false));
        let (next, entry) = external_stored(&kind, &stored);
        let _ = state.on_external_exclusion(next.clone(), &kind, entry);
        assert_eq!(state.save, Save::Pending);
        assert_eq!(state.revision, 2);
        let settings = state.draft.plan(&next).unwrap().settings.expect("a save");
        assert!(settings.is_excluded(&kind, "app-3"));
        assert!(!settings.effective(&EventKind::InstallAdded).enabled);
    }

    #[test]
    fn an_external_exclusion_drops_a_load_in_flight() {
        let kind = EventKind::NetworkThroughput;
        let mut state = TypesState::new();
        state.load = Load::Loading;
        let (next, entry) = external_stored(&kind, &EventSettings::default());
        let _ = state.on_external_exclusion(next.clone(), &kind, entry);
        assert_eq!(state.load, Load::Idle);
        state.on_loaded(Ok(EventSettings::default()));
        assert_eq!(state.load, Load::Idle);
    }

    fn settings_reply(result: Result<EventSettings, Failure>) -> SaveOutcome {
        SaveOutcome {
            settings: Some(result),
            watch: None,
        }
    }

    fn watch_reply(result: Result<EventSettings, Failure>) -> SaveOutcome {
        SaveOutcome {
            settings: None,
            watch: Some(result),
        }
    }

    use ThroughputDirection::{Combined, Inbound, Outbound};

    fn text(state: &TypesState, direction: ThroughputDirection) -> &str {
        &state.thresholds[direction_slot(direction)].text
    }

    fn error(state: &TypesState, direction: ThroughputDirection) -> Option<&String> {
        state.thresholds[direction_slot(direction)].error.as_ref()
    }

    #[test]
    fn a_saved_reply_becomes_the_draft() {
        let mut state = state();
        state.revision = 1;
        state.save = Save::Saving;
        let mut stored = EventSettings::default();
        stored.network_throughput.combined.threshold_mbps = 700;
        stored.network_throughput.outbound.enabled = false;
        state.on_saved(1, settings_reply(Ok(stored)));
        assert_eq!(state.save, Save::Saved);
        assert_eq!(state.draft.threshold_mbps(Combined), 700);
        assert_eq!(text(&state, Combined), "700");
        assert_eq!(text(&state, Inbound), "500");
        assert!(!state.draft.watch(Outbound).enabled);
    }

    #[test]
    fn a_denied_save_reverts_the_draft_to_the_stored_settings() {
        let mut state = TypesState::new();
        state.load = Load::Loading;
        let mut loaded = EventSettings::default();
        loaded.network_throughput.combined.threshold_mbps = 600;
        state.on_loaded(Ok(loaded.clone()));

        state.draft.set_enabled(&EventKind::InstallAdded, false);
        state.draft.set_threshold_text(Combined, "800").unwrap();
        state.thresholds[0].text = "800".into();
        state.revision = 1;
        state.save = Save::Saving;
        let failures = state.on_saved(1, settings_reply(Err(Failure::Denied)));

        assert_eq!(state.save, Save::Idle);
        assert_eq!(failures.len(), 1);
        assert_eq!(state.draft.payload().unwrap(), loaded);
        assert_eq!(text(&state, Combined), "600");
    }

    #[test]
    fn a_denied_watch_change_reverts_only_the_paths_and_system_file_changed() {
        let mut state = state();
        state
            .draft
            .add_path_for(
                WatchList::ExtraPaths,
                "/srv/data",
                uplink_proto::events::PathStyle::Unix,
            )
            .unwrap();
        state
            .draft
            .set_enabled(&EventKind::SystemFileChanged, false);
        state.draft.set_enabled(&EventKind::InstallAdded, false);
        state.revision = 1;
        state.save = Save::Saving;

        // The settings call succeeded and stored the kind change; the watch call was refused.
        let mut stored = EventSettings::default();
        stored.kinds.insert(
            EventKind::InstallAdded,
            KindSetting::new(false, Criticality::Notify),
        );
        let outcome = SaveOutcome {
            settings: Some(Ok(stored)),
            watch: Some(Err(Failure::Denied)),
        };
        let failures = state.on_saved(1, outcome);

        assert_eq!(state.save, Save::Idle);
        assert_eq!(
            failures,
            [SaveFailure {
                title: WATCH_NOT_SAVED,
                failure: Failure::Denied,
            }]
        );
        assert!(state.draft.paths(WatchList::ExtraPaths).is_empty());
        let settings = state.draft.settings();
        assert!(settings.effective(&EventKind::SystemFileChanged).enabled);
        assert!(!settings.effective(&EventKind::InstallAdded).enabled);
    }

    #[test]
    fn a_denied_save_toasts_with_the_elevation_action_and_leaves_no_inline_status() {
        let runtime = runtime();
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        ctx.can_request_elevation = true;
        let client = EventsClient::new(ctx.host.clone());
        let mut state = state();
        state.revision = 1;
        state.save = Save::Saving;
        let _ = state.update(
            Message::Saved(1, watch_reply(Err(Failure::Denied))),
            &client,
            &mut ctx,
        );
        assert_eq!(state.save, Save::Idle);
        let toast = ctx.toasts.options().next().expect("toast");
        assert_eq!(toast.kind, ToastOptions::error("").kind);
        assert_eq!(toast.title.as_deref(), Some(WATCH_NOT_SAVED));
        assert!(toast.action.is_some());
    }

    #[test]
    fn silencing_system_file_changes_without_elevation_toasts_the_reason() {
        let runtime = runtime();
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        ctx.can_request_elevation = true;
        let client = EventsClient::new(ctx.host.clone());
        let mut state = state();
        state.revision = 1;
        state.save = Save::Saving;
        let denial = Failure::rejected(
            "PermissionDenied",
            uplink_proto::events::NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES,
        );
        let _ = state.update(
            Message::Saved(1, watch_reply(Err(denial))),
            &client,
            &mut ctx,
        );
        let toast = ctx.toasts.options().next().expect("toast");
        assert!(
            toast.message.contains("System file changed"),
            "{}",
            toast.message
        );
        assert!(toast.message.contains("administrator"), "{}", toast.message);
        assert!(toast.action.is_some());
    }

    #[test]
    fn ordinary_edits_never_need_administrator() {
        let mut state = state();
        state.stored = EventSettings::default();
        state.draft.set_enabled(&EventKind::InstallAdded, false);
        state
            .draft
            .set_criticality(&EventKind::DeviceAdded, Criticality::Notify);
        let plan = state.draft.plan(&state.stored).unwrap();
        assert!(plan.watch.is_none());
        assert!(plan.settings.is_some());
    }

    #[test]
    fn a_stale_saved_reply_keeps_local_edits() {
        let mut state = state();
        state.revision = 2;
        state.save = Save::Pending;
        let mut stored = EventSettings::default();
        stored.network_throughput.combined.threshold_mbps = 700;
        state.on_saved(1, settings_reply(Ok(stored)));
        assert_eq!(state.save, Save::Pending);
        assert_eq!(state.draft.threshold_mbps(Combined), 1000);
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
        for direction in DIRECTIONS {
            let before = state.draft.threshold_mbps(direction);
            for bad in ["0", "100001", "text"] {
                let _ = state.edit_threshold(direction, bad.into());
                assert!(error(&state, direction).is_some(), "{bad}");
                assert_eq!(text(&state, direction), bad);
                assert_eq!(state.revision, 0);
                assert_eq!(state.draft.threshold_mbps(direction), before);
            }
        }
    }

    #[test]
    fn each_direction_validates_on_its_own() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let mut state = state();
        let _ = state.edit_threshold(Inbound, "nope".into());
        let _ = state.edit_threshold(Outbound, "250".into());
        assert!(error(&state, Inbound).is_some());
        assert!(error(&state, Outbound).is_none());
        assert!(error(&state, Combined).is_none());
        assert_eq!(state.draft.threshold_mbps(Outbound), 250);
    }

    #[test]
    fn an_invalid_disabled_direction_still_saves_and_cannot_be_enabled() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let mut state = state();
        let _ = state.set_direction_enabled(Inbound, false);
        let _ = state.edit_threshold(Inbound, "nope".into());
        assert_eq!(state.revision, 1);
        assert!(state.draft.payload().is_ok());
        let _ = state.set_direction_enabled(Inbound, true);
        assert_eq!(state.revision, 1);
        assert!(!state.draft.watch(Inbound).enabled);
        let _ = state.edit_threshold(Inbound, "300".into());
        let _ = state.set_direction_enabled(Inbound, true);
        assert!(state.draft.watch(Inbound).enabled);
    }

    #[test]
    fn saving_builds_the_expected_throughput_watch() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let mut state = state();
        let _ = state.edit_threshold(Combined, "750".into());
        let _ = state.set_direction_enabled(Inbound, false);
        let _ = state.edit_threshold(Outbound, "20".into());
        assert_eq!(state.revision, 3);
        let watch = state.draft.payload().unwrap().network_throughput;
        assert_eq!(watch.combined, DirectionWatch::new(true, 750));
        assert_eq!(watch.inbound, DirectionWatch::new(false, 500));
        assert_eq!(watch.outbound, DirectionWatch::new(true, 20));
    }

    #[test]
    fn resetting_a_direction_restores_its_default_and_clears_its_error() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let mut state = state();
        let _ = state.edit_threshold(Combined, "750".into());
        let _ = state.edit_threshold(Combined, "0".into());
        let _ = state.edit_threshold(Outbound, "20".into());
        let _ = state.apply_edit(Message::ResetThreshold(Combined));
        assert_eq!(state.draft.threshold_mbps(Combined), 1000);
        assert_eq!(text(&state, Combined), "1000");
        assert!(error(&state, Combined).is_none());
        assert_eq!(state.draft.threshold_mbps(Outbound), 20);
    }

    #[test]
    fn reset_all_restores_1000_500_500() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let mut state = state();
        let _ = state.edit_threshold(Combined, "5".into());
        let _ = state.edit_threshold(Inbound, "6".into());
        let _ = state.edit_threshold(Outbound, "7".into());
        let _ = state.apply_edit(Message::ResetAll);
        assert_eq!(
            DIRECTIONS.map(|d| text(&state, d).to_owned()),
            ["1000", "500", "500"]
        );
        assert!(state.draft.all_default());
    }

    #[test]
    fn search_changes_only_the_query() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let client = EventsClient::new(ctx.host.clone());
        let mut state = state();
        let _ = state.apply_edit(Message::Toggle(EventKind::InstallAdded, false));
        let (save, revision, draft) = (state.save.clone(), state.revision, state.draft.clone());
        let _ = state.update(Message::Search("disk".into()), &client, &mut ctx);
        assert_eq!(state.search, "disk");
        assert_eq!(state.save, save);
        assert_eq!(state.revision, revision);
        assert_eq!(state.draft, draft);
    }

    const APP: &str = "^/opt/one$";

    /// A loaded page over a service that understands patterns, with one legacy app exclusion and
    /// one pattern exclusion of the kind.
    fn pattern_state(kind: &EventKind) -> (TypesState, EventSettings) {
        let stored = EventSettings::default()
            .with_exclusion(
                kind,
                EntityExclusion::new("app-1", "one.exe", Some("/opt/one".into())),
            )
            .with_exclusion(
                kind,
                EntityExclusion::new("pattern:2", "two", None).with_pattern("^two$"),
            );
        let mut state = TypesState::new();
        state.load = Load::Loading;
        state.on_loaded(Ok(stored.clone()));
        state.patterns_supported = true;
        (state, stored)
    }

    fn pattern_of(state: &TypesState, kind: &EventKind, key: &str) -> Option<String> {
        state.draft.exclusions(kind).find(key)?.pattern.clone()
    }

    #[test]
    fn editing_a_pattern_updates_the_draft_keeps_the_key_and_schedules_a_save() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkFirstSeen;
        let (mut state, stored) = pattern_state(&kind);
        let _ = state.edit_pattern(kind.clone(), 1, "^deux$".into());
        assert_eq!(
            pattern_of(&state, &kind, "pattern:2").as_deref(),
            Some("^deux$")
        );
        assert_eq!(state.draft.exclusions(&kind).len(), 2);
        assert_eq!(state.revision, 1);
        assert_eq!(state.save, Save::Pending);
        let sent = state.draft.plan(&stored).unwrap().settings.expect("a save");
        assert!(sent.exclusions_for(&kind).find("pattern:2").is_some());
        assert!(state.refusal(&kind).is_none());
    }

    #[test]
    fn an_invalid_pattern_sets_a_row_error_and_is_not_sent() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkFirstSeen;
        let (mut state, stored) = pattern_state(&kind);
        for bad in ["(", "", "^one$"] {
            let text = if bad == "^one$" { "^two$" } else { bad };
            let index = if bad == "^one$" { 0 } else { 1 };
            let _ = state.edit_pattern(kind.clone(), index, text.to_owned());
            let entry = state.draft.exclusions(&kind).get(index).unwrap().clone();
            let input = state.pattern_input(&kind, &entry);
            assert_eq!(input.text, text);
            assert!(input.error.is_some(), "{bad:?}");
            assert_eq!(state.revision, 0, "{bad:?} is not saved");
            assert_eq!(state.draft.settings(), &stored);
        }
    }

    #[test]
    fn a_valid_edit_clears_the_row_error() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkFirstSeen;
        let (mut state, _) = pattern_state(&kind);
        let _ = state.edit_pattern(kind.clone(), 1, "(".into());
        let _ = state.edit_pattern(kind.clone(), 1, "^ok$".into());
        let entry = state.draft.exclusions(&kind).get(1).unwrap().clone();
        assert!(state.pattern_input(&kind, &entry).error.is_none());
        assert_eq!(state.revision, 1);
    }

    #[test]
    fn a_legacy_row_stays_unchanged_until_a_valid_pattern_is_entered() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkFirstSeen;
        let (mut state, stored) = pattern_state(&kind);
        assert_eq!(pattern_of(&state, &kind, "app-1"), None);
        let _ = state.edit_pattern(kind.clone(), 0, String::new());
        let _ = state.edit_pattern(kind.clone(), 0, "(".into());
        assert_eq!(state.draft.settings(), &stored);
        assert_eq!(state.revision, 0);
        let _ = state.edit_pattern(kind.clone(), 0, APP.into());
        assert_eq!(pattern_of(&state, &kind, "app-1").as_deref(), Some(APP));
        assert_eq!(state.revision, 1);
        let entry = state.draft.exclusions(&kind).get(0).unwrap();
        assert_eq!(
            (entry.key.as_str(), entry.label.as_str()),
            ("app-1", "one.exe")
        );
    }

    #[test]
    fn an_added_row_is_not_sent_until_it_holds_a_valid_pattern_and_then_gets_a_pattern_key() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::InstallAdded;
        let (mut state, stored) = pattern_state(&EventKind::NetworkFirstSeen);
        let _ = state.add_blank_row(kind.clone());
        let _ = state.add_blank_row(kind.clone());
        assert_eq!(
            state.blank_rows_of(&kind).count(),
            1,
            "one empty row at a time"
        );
        assert_eq!(state.revision, 0);
        assert_eq!(state.draft.settings(), &stored);

        let _ = state.edit_pattern(kind.clone(), 0, "(".into());
        assert!(state.blank_rows_of(&kind).next().unwrap().error.is_some());
        assert_eq!(state.revision, 0);

        let _ = state.edit_pattern(kind.clone(), 0, "^pkg$".into());
        assert_eq!(state.blank_rows_of(&kind).count(), 0);
        assert_eq!(state.revision, 1);
        let entry = state
            .draft
            .exclusions(&kind)
            .get(0)
            .expect("an entry")
            .clone();
        assert!(entry.key.starts_with("pattern:"), "{}", entry.key);
        assert_eq!(entry.pattern.as_deref(), Some("^pkg$"));
        let _ = state.edit_pattern(kind.clone(), 0, "^pkg2$".into());
        assert_eq!(state.draft.exclusions(&kind).get(0).unwrap().key, entry.key);
    }

    #[test]
    fn removing_an_unsaved_row_sends_nothing() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkFirstSeen;
        let (mut state, _) = pattern_state(&kind);
        let _ = state.add_blank_row(kind.clone());
        let _ = state.remove_row(&kind, 2);
        assert_eq!(state.blank_rows_of(&kind).count(), 0);
        assert_eq!(state.revision, 0);
        let _ = state.remove_row(&kind, 0);
        assert_eq!(state.revision, 1);
    }

    #[test]
    fn a_system_file_pattern_edit_is_planned_as_a_privileged_change() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::SystemFileChanged;
        let (mut state, stored) = pattern_state(&kind);
        let _ = state.edit_pattern(kind.clone(), 1, "^/etc/new$".into());
        let plan = state.draft.plan(&stored).unwrap();
        let guard = plan.watch.expect("the privileged call");
        let sent = guard.system_file_exclusions.expect("the list");
        assert_eq!(
            sent.find("pattern:2").unwrap().pattern.as_deref(),
            Some("^/etc/new$")
        );
        assert!(plan.settings.is_none(), "the stored list is kept");

        state.save = Save::Saving;
        let failures = state.on_saved(
            state.revision,
            SaveOutcome {
                settings: None,
                watch: Some(Err(Failure::Denied)),
            },
        );
        assert_eq!(failures.len(), 1);
        assert_eq!(state.draft.exclusions(&kind), stored.exclusions_for(&kind));
        let entry = state.draft.exclusions(&kind).get(1).unwrap().clone();
        assert_eq!(state.pattern_input(&kind, &entry).text, "^two$");
    }

    #[test]
    fn a_rejected_save_shows_the_reason_against_the_changed_kind_only() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkFirstSeen;
        let (mut state, _) = pattern_state(&kind);
        let _ = state.edit_pattern(kind.clone(), 1, "^deux$".into());
        state.save = Save::Saving;
        let failures = state.on_saved(
            state.revision,
            settings_reply(Err(Failure::rejected("BadRequest", "Pattern refused"))),
        );
        assert_eq!(failures.len(), 1);
        assert_eq!(state.refusal(&kind), Some("Pattern refused"));
        assert_eq!(state.refusal(&EventKind::InstallAdded), None);
        let _ = state.edit_pattern(kind.clone(), 1, "^trois$".into());
        assert_eq!(state.refusal(&kind), None, "the next edit clears it");
    }

    #[test]
    fn an_older_service_cannot_edit_or_add_but_can_still_remove() {
        let runtime = runtime();
        let _guard = runtime.enter();
        let kind = EventKind::NetworkFirstSeen;
        let (mut state, stored) = pattern_state(&kind);
        state.patterns_supported = false;
        assert!(!state.patterns_editable());
        let _ = state.edit_pattern(kind.clone(), 1, "^x$".into());
        let _ = state.add_blank_row(kind.clone());
        assert_eq!(state.draft.settings(), &stored);
        assert_eq!(state.blank_rows_of(&kind).count(), 0);
        assert_eq!(state.revision, 0);
        let _ = state.apply_edit(Message::RemoveExclusion(kind.clone(), 0));
        assert_eq!(state.revision, 1);

        state.patterns_supported = true;
        assert!(state.patterns_editable());
        let _ = state.edit_pattern(kind.clone(), 0, "^x$".into());
        assert_eq!(state.revision, 2);
    }

    #[test]
    fn the_connected_version_decides_whether_patterns_are_supported() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = AppCtx::detached(rt.handle().clone());
        let _guard = rt.enter();
        let client = EventsClient::new(ctx.host.clone());
        let mut state = state();
        let connected = |version: &str| ConnectionStatus::Connected {
            protocol_version: 3,
            agent_version: version.into(),
        };
        for (version, supported) in [
            ("1.2.9", false),
            ("1.3.0", true),
            (env!("CARGO_PKG_VERSION"), true),
        ] {
            ctx.connection = connected(version);
            let _ = state.update(Message::Search(String::new()), &client, &mut ctx);
            assert_eq!(state.patterns_supported, supported, "{version}");
        }
        ctx.connection = ConnectionStatus::Disconnected {
            last_error: None,
            access_denied: false,
            retry_in_ms: 100,
        };
        let _ = state.update(Message::Search(String::new()), &client, &mut ctx);
        assert!(!state.patterns_supported);
    }
}
