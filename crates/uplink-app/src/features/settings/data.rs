//! Data storage tab: how long history is kept, the database size cap and the reading interval.
//!
//! The retention windows live in the agent's storage settings and the reading interval in its
//! resources settings, so one Save writes whichever of the two changed.

use std::ops::RangeInclusive;

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Task};
use uplink_proto::agent::{
    StorageSettings, DETAILED_HISTORY_HOURS, EVENT_LOG_DAYS, HOURLY_HISTORY_DAYS, MAX_DATABASE_GB,
    MINUTE_HISTORY_DAYS,
};
use uplink_proto::resources::{ResourceSettings, MIN_SAMPLE_INTERVAL_MS};

use super::client::{Failure, SettingsClient};
use super::form::{action, error_line, field, hint, panel, scroll_page, text_field, Save};
use super::validation::{
    parse_number, seconds_text, validate_sampling_seconds, validate_whole_in,
    MAX_SAMPLE_INTERVAL_MS,
};
use crate::kit::modal::Modal;
use crate::shell::ctx::ViewCtx;
use crate::theme::{ButtonKind, Palette};

/// Storage and sampling settings are service-wide: on Linux they need an
/// administrator to approve the polkit prompt.
fn denied() -> &'static str {
    if cfg!(windows) {
        "Changing how long history is kept needs Arcane Uplink started as administrator."
    } else {
        "Changing how long history is kept needs administrator authorization."
    }
}

const LOAD_FAILED: &str = "Could not load the data storage settings from the Arcane Uplink \
                           service. If the service is an older version, update it and reopen \
                           this page.";
const UNAVAILABLE: &str = "Could not reach the Arcane Uplink service. Start it and try again.";
const FAILED: &str = "Could not save the data storage settings. Check the values and try again.";
const ORDER: &str = "Detailed readings cannot be kept longer than minute history, and minute \
                     history cannot be kept longer than hourly history.";

type Loaded = Box<(StorageSettings, ResourceSettings)>;

#[derive(Debug, Clone)]
pub enum Message {
    Load,
    Loaded(Result<Loaded, Failure>),
    Detailed(String),
    Minute(String),
    Hourly(String),
    EventLog(String),
    MaxSize(String),
    Sampling(String),
    Save,
    ConfirmSave,
    CancelSave,
    Saved(Result<Loaded, Failure>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Inputs {
    detailed: String,
    minute: String,
    hourly: String,
    event_log: String,
    max_size: String,
    sampling: String,
}

impl Inputs {
    fn from_settings(storage: &StorageSettings, resources: &ResourceSettings) -> Self {
        Self {
            detailed: storage.detailed_history_hours.to_string(),
            minute: storage.minute_history_days.to_string(),
            hourly: storage.hourly_history_days.to_string(),
            event_log: storage.event_log_days.to_string(),
            max_size: storage.max_database_gb.to_string(),
            sampling: seconds_text(resources.sample_interval_ms),
        }
    }
}

/// What each field currently parses to.
struct Checked {
    detailed: Result<u32, String>,
    minute: Result<u32, String>,
    hourly: Result<u32, String>,
    event_log: Result<u32, String>,
    max_size: Result<u32, String>,
    sampling: Result<u32, String>,
    /// Set when every window is in range but their order is not.
    order: Option<&'static str>,
}

impl Checked {
    fn new(inputs: &Inputs) -> Self {
        let whole = |text: &str, name: &str, range: &RangeInclusive<u32>| {
            validate_whole_in(parse_number(text), name, range.clone())
        };
        let mut checked = Self {
            detailed: whole(
                &inputs.detailed,
                "Detailed readings",
                &DETAILED_HISTORY_HOURS,
            ),
            minute: whole(&inputs.minute, "Minute history", &MINUTE_HISTORY_DAYS),
            hourly: whole(&inputs.hourly, "Hourly history", &HOURLY_HISTORY_DAYS),
            event_log: whole(&inputs.event_log, "Event log", &EVENT_LOG_DAYS),
            max_size: whole(&inputs.max_size, "Maximum database size", &MAX_DATABASE_GB),
            sampling: validate_sampling_seconds(&inputs.sampling),
            order: None,
        };
        if let Some(storage) = checked.storage() {
            if storage.validate().is_err() {
                checked.order = Some(ORDER);
            }
        }
        checked
    }

    fn storage(&self) -> Option<StorageSettings> {
        Some(StorageSettings {
            detailed_history_hours: *self.detailed.as_ref().ok()?,
            minute_history_days: *self.minute.as_ref().ok()?,
            hourly_history_days: *self.hourly.as_ref().ok()?,
            event_log_days: *self.event_log.as_ref().ok()?,
            max_database_gb: *self.max_size.as_ref().ok()?,
        })
    }

    /// The values to save, when every field and the window order are valid.
    fn valid(&self) -> Option<(StorageSettings, u32)> {
        if self.order.is_some() {
            return None;
        }
        Some((self.storage()?, *self.sampling.as_ref().ok()?))
    }
}

/// True when `new` keeps less history than `old`, which the agent deletes at its next cleanup.
fn shrinks(old: &StorageSettings, new: &StorageSettings) -> bool {
    new.detailed_history_hours < old.detailed_history_hours
        || new.minute_history_days < old.minute_history_days
        || new.hourly_history_days < old.hourly_history_days
        || new.event_log_days < old.event_log_days
        || new.max_database_gb < old.max_database_gb
}

#[derive(Debug)]
pub struct State {
    loaded: Option<Loaded>,
    inputs: Inputs,
    /// The service could not be reached when the tab last loaded.
    unavailable: bool,
    /// What to tell the user when the tab last failed to load.
    load_problem: Option<String>,
    loading: bool,
    confirming: bool,
    save: Save,
}

impl Default for State {
    fn default() -> Self {
        Self {
            loaded: None,
            inputs: Inputs::from_settings(
                &StorageSettings::default(),
                &ResourceSettings::default(),
            ),
            unavailable: false,
            load_problem: None,
            loading: false,
            confirming: false,
            save: Save::Idle,
        }
    }
}

impl State {
    pub fn load(&mut self, client: &SettingsClient) -> Task<Message> {
        self.loading = true;
        let client = client.clone();
        Task::perform(
            async move {
                let storage = client.clone().storage().await?;
                let resources = client.resource_settings().await?;
                Ok(Box::new((storage, resources)))
            },
            Message::Loaded,
        )
    }

    pub fn update(&mut self, message: Message, client: &SettingsClient) -> Task<Message> {
        match message {
            Message::Load => return self.load(client),
            Message::Loaded(result) => {
                self.loading = false;
                match result {
                    Ok(loaded) => {
                        self.inputs = Inputs::from_settings(&loaded.0, &loaded.1);
                        self.loaded = Some(loaded);
                        self.unavailable = false;
                        self.load_problem = None;
                    }
                    Err(failure) => {
                        tracing::warn!(error = %failure.message(), "loading data storage settings failed");
                        self.unavailable = failure.is_unavailable();
                        self.load_problem = Some(load_problem_text(&failure));
                    }
                }
            }
            Message::Detailed(text) => self.edit(|i| i.detailed = text),
            Message::Minute(text) => self.edit(|i| i.minute = text),
            Message::Hourly(text) => self.edit(|i| i.hourly = text),
            Message::EventLog(text) => self.edit(|i| i.event_log = text),
            Message::MaxSize(text) => self.edit(|i| i.max_size = text),
            Message::Sampling(text) => self.edit(|i| i.sampling = text),
            Message::Save => {
                let Some((storage, _)) = self.pending_change() else {
                    return Task::none();
                };
                let loaded = self.loaded.as_ref().map(|l| l.0);
                if loaded.is_some_and(|old| shrinks(&old, &storage)) {
                    self.confirming = true;
                } else {
                    return self.start_save(client);
                }
            }
            Message::ConfirmSave => {
                self.confirming = false;
                return self.start_save(client);
            }
            Message::CancelSave => self.confirming = false,
            Message::Saved(result) => {
                self.save = match &result {
                    Ok(_) => Save::Done,
                    Err(failure) => {
                        tracing::warn!(error = %failure.message(), "saving data storage settings failed");
                        Save::Failed(failure_text(failure).into())
                    }
                };
                if let Ok(saved) = result {
                    self.inputs = Inputs::from_settings(&saved.0, &saved.1);
                    self.loaded = Some(saved);
                }
            }
        }
        Task::none()
    }

    fn edit(&mut self, change: impl FnOnce(&mut Inputs)) {
        change(&mut self.inputs);
        self.save = Save::Idle;
    }

    fn editable(&self) -> bool {
        self.loaded.is_some() && !self.unavailable
    }

    /// The valid values that differ from what the service holds, when a save makes sense.
    fn pending_change(&self) -> Option<(StorageSettings, u32)> {
        let loaded = self.loaded.as_ref()?;
        if self.unavailable || self.save.is_pending() {
            return None;
        }
        let (storage, ms) = Checked::new(&self.inputs).valid()?;
        (storage != loaded.0 || ms != loaded.1.sample_interval_ms).then_some((storage, ms))
    }

    fn start_save(&mut self, client: &SettingsClient) -> Task<Message> {
        let (Some((storage, ms)), Some(loaded)) = (self.pending_change(), self.loaded.as_ref())
        else {
            return Task::none();
        };
        let (old_storage, old_resources) = (loaded.0, loaded.1.clone());
        self.save = Save::Pending;
        let client = client.clone();
        Task::perform(
            async move {
                let saved_storage = if storage != old_storage {
                    client.clone().set_storage(storage).await?
                } else {
                    old_storage
                };
                let saved_resources = if ms != old_resources.sample_interval_ms {
                    let mut resources = old_resources;
                    resources.sample_interval_ms = ms;
                    client.save_resource_settings(resources).await?
                } else {
                    old_resources
                };
                Ok(Box::new((saved_storage, saved_resources)))
            },
            Message::Saved,
        )
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let editable = self.editable();
        let checked = Checked::new(&self.inputs);
        let defaults = StorageSettings::default();
        let input = |on_input: fn(String) -> Message| editable.then_some(on_input);
        let range_help = |what: &str, range: &RangeInclusive<u32>, unit: &str, default: u32| {
            format!(
                "{what} {} to {} {unit}. Default {default}.",
                range.start(),
                range.end()
            )
        };

        let mut body = column![].spacing(14);
        if let Some(problem) = self.load_problem.as_ref().filter(|_| !editable) {
            if !self.loading {
                body = body.push(hint(problem.clone(), p));
            }
        }
        body = body
            .push(storage_field(
                "Detailed readings kept for (hours)",
                range_help(
                    "Every reading as it was taken.",
                    &DETAILED_HISTORY_HOURS,
                    "hours",
                    defaults.detailed_history_hours,
                ),
                &self.inputs.detailed,
                input(Message::Detailed),
                checked.detailed.as_ref().err(),
                p,
            ))
            .push(storage_field(
                "Minute history kept for (days)",
                range_help(
                    "One summary per minute.",
                    &MINUTE_HISTORY_DAYS,
                    "days",
                    defaults.minute_history_days,
                ),
                &self.inputs.minute,
                input(Message::Minute),
                checked.minute.as_ref().err(),
                p,
            ))
            .push(storage_field(
                "Hourly history kept for (days)",
                range_help(
                    "One summary per hour.",
                    &HOURLY_HISTORY_DAYS,
                    "days",
                    defaults.hourly_history_days,
                ),
                &self.inputs.hourly,
                input(Message::Hourly),
                checked.hourly.as_ref().err(),
                p,
            ))
            .push(storage_field(
                "Event log kept for (days)",
                range_help(
                    "How long events and alert history are listed.",
                    &EVENT_LOG_DAYS,
                    "days",
                    defaults.event_log_days,
                ),
                &self.inputs.event_log,
                input(Message::EventLog),
                checked.event_log.as_ref().err(),
                p,
            ))
            .push(storage_field(
                "Maximum database size (GB)",
                range_help(
                    "The most disk space history may use.",
                    &MAX_DATABASE_GB,
                    "GB",
                    defaults.max_database_gb,
                ),
                &self.inputs.max_size,
                input(Message::MaxSize),
                checked.max_size.as_ref().err(),
                p,
            ))
            .push(storage_field(
                "Take a reading every (seconds)",
                format!(
                    "How often resource readings are taken. {} to {} seconds. Default {}.",
                    seconds_text(MIN_SAMPLE_INTERVAL_MS),
                    seconds_text(MAX_SAMPLE_INTERVAL_MS),
                    seconds_text(ResourceSettings::default().sample_interval_ms),
                ),
                &self.inputs.sampling,
                input(Message::Sampling),
                checked.sampling.as_ref().err(),
                p,
            ));
        if let Some(order) = checked.order {
            body = body.push(error_line(order, p));
        }

        let can_save = self.pending_change().is_some();
        body = body.push(
            row![
                action(
                    if self.save.is_pending() {
                        "Saving..."
                    } else {
                        "Save"
                    },
                    can_save.then_some(Message::Save),
                    ButtonKind::Primary,
                    p,
                ),
                self.save.view("Saved", p),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        );

        let page = scroll_page(panel("Data storage", body, p), p);
        if !self.confirming {
            return page;
        }
        let footer = row![
            action("Cancel", Some(Message::CancelSave), ButtonKind::Ghost, p),
            action(
                "Save and delete older history",
                Some(Message::ConfirmSave),
                ButtonKind::Danger,
                p,
            ),
        ]
        .spacing(8);
        Modal::new(
            page,
            text("Shorter history deletes older readings at the next cleanup. This cannot be undone.")
                .size(13)
                .color(p.text),
            Message::CancelSave,
        )
        .title("Delete older history?")
        .footer(footer)
        .view(p)
    }
}

/// Why the tab is read-only after a failed load. A connected service that cannot answer is
/// not "disconnected", so only the unavailable cases use the connection wording.
fn load_problem_text(failure: &Failure) -> String {
    if failure.is_unavailable() {
        failure.message()
    } else {
        LOAD_FAILED.to_owned()
    }
}

fn failure_text(failure: &Failure) -> &'static str {
    match failure {
        Failure::Denied => denied(),
        failure if failure.is_unavailable() => UNAVAILABLE,
        _ => FAILED,
    }
}

/// A label, input, help line and inline error, in a fixed order so the field keeps its shape.
fn storage_field<'a>(
    label: &str,
    help: String,
    value: &str,
    on_input: Option<fn(String) -> Message>,
    error: Option<&String>,
    p: Palette,
) -> Element<'a, Message> {
    let mut column = column![
        field(label, text_field("", value, on_input, 160, p), p),
        hint(help, p),
    ]
    .spacing(4);
    if let Some(error) = error {
        column = column.push(error_line(error.clone(), p));
    }
    column.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy;
    use crate::features::settings::testing;

    fn client() -> (tokio::runtime::Runtime, SettingsClient) {
        let (runtime, ctx) = testing::ctx();
        let client = SettingsClient::new(ctx.host.clone());
        (runtime, client)
    }

    fn loaded() -> Loaded {
        Box::new((StorageSettings::default(), ResourceSettings::default()))
    }

    fn ready() -> State {
        let (_rt, client) = client();
        let mut state = State::default();
        let _ = state.update(Message::Loaded(Ok(loaded())), &client);
        state
    }

    #[test]
    fn loading_fills_the_fields_from_the_service() {
        let (_rt, client) = client();
        let mut state = State::default();
        let mut data = loaded();
        data.0.minute_history_days = 7;
        data.1.sample_interval_ms = 250;
        let _ = state.update(Message::Loaded(Ok(data)), &client);
        assert_eq!(state.inputs.minute, "7");
        assert_eq!(state.inputs.sampling, "0.25");
        assert!(state.editable());
    }

    #[test]
    fn saving_a_longer_window_goes_straight_through_and_updates_the_loaded_values() {
        let (_rt, client) = client();
        let mut state = ready();
        let _ = state.update(Message::Minute("60".into()), &client);
        let _ = state.update(Message::Save, &client);
        assert!(!state.confirming);
        assert!(state.save.is_pending());

        let mut saved = loaded();
        saved.0.minute_history_days = 60;
        let _ = state.update(Message::Saved(Ok(saved)), &client);
        assert_eq!(state.save, Save::Done);
        assert_eq!(state.loaded.as_ref().unwrap().0.minute_history_days, 60);
        assert!(state.pending_change().is_none());
    }

    #[test]
    fn saving_a_shorter_window_asks_first() {
        let (_rt, client) = client();
        let mut state = ready();
        let _ = state.update(Message::Minute("7".into()), &client);
        let _ = state.update(Message::Save, &client);
        assert!(state.confirming);
        assert!(!state.save.is_pending());

        let _ = state.update(Message::CancelSave, &client);
        assert!(!state.confirming);
        assert!(!state.save.is_pending());

        let _ = state.update(Message::Save, &client);
        let _ = state.update(Message::ConfirmSave, &client);
        assert!(!state.confirming);
        assert!(state.save.is_pending());
    }

    #[test]
    fn a_smaller_size_cap_also_asks_first() {
        let (_rt, client) = client();
        let mut state = ready();
        let _ = state.update(Message::MaxSize("2".into()), &client);
        let _ = state.update(Message::Save, &client);
        assert!(state.confirming);
    }

    #[test]
    fn changing_only_the_reading_interval_needs_no_confirmation() {
        let (_rt, client) = client();
        let mut state = ready();
        let _ = state.update(Message::Sampling("0.5".into()), &client);
        assert_eq!(state.pending_change().map(|c| c.1), Some(500));
        let _ = state.update(Message::Save, &client);
        assert!(!state.confirming);
        assert!(state.save.is_pending());
    }

    #[test]
    fn invalid_values_cannot_be_saved_and_name_their_field() {
        let (_rt, client) = client();
        let mut state = ready();
        let _ = state.update(Message::Detailed("0".into()), &client);
        let _ = state.update(Message::EventLog("x".into()), &client);
        let _ = state.update(Message::Sampling("0.1".into()), &client);
        let checked = Checked::new(&state.inputs);
        assert_eq!(
            checked.detailed.unwrap_err(),
            "Detailed readings must be a whole number from 1 to 168."
        );
        assert!(checked.event_log.unwrap_err().starts_with("Event log"));
        assert!(checked.sampling.is_err());
        let _ = state.update(Message::Save, &client);
        assert!(!state.save.is_pending() && !state.confirming);
    }

    #[test]
    fn misordered_windows_are_refused() {
        let (_rt, client) = client();
        let mut state = ready();
        let _ = state.update(Message::Hourly("30".into()), &client);
        let _ = state.update(Message::Minute("60".into()), &client);
        assert_eq!(Checked::new(&state.inputs).order, Some(ORDER));
        assert!(state.pending_change().is_none());
    }

    #[test]
    fn a_denied_save_shows_the_administrator_text() {
        let (_rt, client) = client();
        let mut state = ready();
        let _ = state.update(Message::Minute("60".into()), &client);
        let _ = state.update(Message::Save, &client);
        let _ = state.update(Message::Saved(Err(Failure::Denied)), &client);
        assert_eq!(state.save, Save::Failed(denied().into()));
        assert_eq!(state.loaded.as_ref().unwrap().0.minute_history_days, 30);
    }

    #[test]
    fn other_failures_use_plain_text() {
        let failed = Failure::Failed("serde: missing field `x`".into());
        assert_eq!(failure_text(&failed), FAILED);
        let gone = Failure::NotConnected;
        assert_eq!(failure_text(&gone), UNAVAILABLE);
    }

    #[test]
    fn without_the_service_the_fields_are_disabled() {
        let (_rt, client) = client();
        let mut state = State::default();
        let unreachable = Failure::NotConnected;
        let _ = state.update(Message::Loaded(Err(unreachable)), &client);
        assert!(!state.editable());
        assert_eq!(state.load_problem.as_deref(), Some(copy::NOT_CONNECTED));
        let _ = state.update(Message::Minute("60".into()), &client);
        let _ = state.update(Message::Save, &client);
        assert!(!state.save.is_pending());
    }

    #[test]
    fn a_connected_service_that_cannot_answer_is_not_called_disconnected() {
        let (_rt, client) = client();
        let mut state = State::default();
        let refused = Failure::Failed("unknown variant `Storage`".into());
        let _ = state.update(Message::Loaded(Err(refused)), &client);
        assert!(!state.editable());
        assert_eq!(state.load_problem.as_deref(), Some(LOAD_FAILED));
        let _ = state.update(Message::Loaded(Ok(loaded())), &client);
        assert!(state.editable());
        assert_eq!(state.load_problem, None);
    }

    #[test]
    fn an_unchanged_form_has_nothing_to_save() {
        assert!(ready().pending_change().is_none());
    }

    #[test]
    fn sampling_converts_between_seconds_and_milliseconds() {
        let (_rt, client) = client();
        let mut state = ready();
        assert_eq!(state.inputs.sampling, "1");
        let _ = state.update(Message::Sampling("2.5".into()), &client);
        assert_eq!(state.pending_change().map(|c| c.1), Some(2500));
        assert_eq!(seconds_text(2500), "2.5");
    }
}
