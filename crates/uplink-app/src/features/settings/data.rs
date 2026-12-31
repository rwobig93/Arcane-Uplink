//! Data storage tab: how long history is kept, the database size cap, the reading interval,
//! whether per-app usage is recorded and whether disk health is read. What disk health is missing
//! and its setup are in [`super::disk_setup`].
//!
//! The retention windows live in the agent's storage settings and the reading interval and the
//! two switches in its resources settings, so one Save writes whichever of the two changed.

use std::ops::RangeInclusive;

use iced::widget::operation::focus;
use iced::widget::{column, row, text, Id};
use iced::{Alignment, Element, Subscription, Task};
use uplink_proto::agent::{
    StorageSettings, DETAILED_HISTORY_HOURS, EVENT_LOG_DAYS, HOURLY_HISTORY_DAYS, MAX_DATABASE_GB,
    MINUTE_HISTORY_DAYS, NETWORK_HISTORY_DAYS, PATH_HISTORY_DAYS, PROBE_DETAIL_DAYS,
};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::resources::{
    ResourceCapabilities, ResourceSettings, SmartProblem, MAX_SAMPLE_INTERVAL_MS,
    MIN_SAMPLE_INTERVAL_MS,
};

use super::agent::disk_health_supported;
use super::client::{Failure, SettingsClient};
use super::compact;
use super::disk_setup;
use super::form::{action, error_line, field, hint, panel, scroll_page_with_id, text_field, Save};
use super::validation::{parse_number, seconds_text, validate_sampling_seconds, validate_whole_in};
use crate::kit::checkbox;
use crate::kit::focus_reveal::reveal_focused;
use crate::kit::modal::{self, Modal};
use crate::kit::toast::ToastOptions;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::selection::Progress;
use crate::theme::{ButtonKind, Palette};

const LOAD_FAILED: &str = "Could not load the data storage settings from the Arcane Uplink \
                           service. If the service is an older version, update it and reopen \
                           this page.";
/// The tab's scroll page.
const PAGE: Id = Id::new("settings-data");
const DISK_HEALTH_SWITCH: Id = Id::new("disk-health-switch");
const SAVE_FAILED: &str = "Could not save the data storage settings";
const HISTORY_FAILED: &str = "Could not save the history limits";
const HISTORY_SAVED: &str = "History limits saved";
const READINGS_FAILED: &str = "Could not save the reading settings";
const READINGS_SAVED: &str = "Reading settings saved";
const ORDER: &str = "Detailed readings cannot be kept longer than minute history, and minute \
                     history cannot be kept longer than hourly history.";

type Loaded = Box<(StorageSettings, ResourceSettings)>;

/// The outcome of each part of one Save; `None` for a part that had nothing to change.
#[derive(Debug, Clone, Default)]
pub struct SaveReport {
    storage: Option<Result<StorageSettings, Failure>>,
    resources: Option<Result<ResourceSettings, Failure>>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Load,
    Loaded(Result<Loaded, Failure>),
    Detailed(String),
    Minute(String),
    Hourly(String),
    EventLog(String),
    PathHistory(String),
    ProbeDetail(String),
    NetworkHistory(String),
    MaxSize(String),
    Sampling(String),
    ProcessHistory(bool),
    DiskHealth(bool),
    Capabilities(Option<Box<ResourceCapabilities>>),
    DiskSetup(disk_setup::Message),
    Save,
    ConfirmSave,
    CancelSave,
    Saved(Box<SaveReport>),
    Compact(compact::Message),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Inputs {
    detailed: String,
    minute: String,
    hourly: String,
    event_log: String,
    path_history: String,
    probe_detail: String,
    network_history: String,
    max_size: String,
    sampling: String,
    process_history: bool,
    disk_health: bool,
}

impl Inputs {
    fn from_settings(storage: &StorageSettings, resources: &ResourceSettings) -> Self {
        Self {
            detailed: storage.detailed_history_hours.to_string(),
            minute: storage.minute_history_days.to_string(),
            hourly: storage.hourly_history_days.to_string(),
            event_log: storage.event_log_days.to_string(),
            path_history: storage.path_history_days.to_string(),
            probe_detail: storage.probe_detail_days.to_string(),
            network_history: storage.network_history_days.to_string(),
            max_size: storage.max_database_gb.to_string(),
            sampling: seconds_text(resources.sample_interval_ms),
            process_history: resources.process_history_enabled,
            disk_health: resources.smart_enabled,
        }
    }
}

/// What each field currently parses to.
struct Checked {
    detailed: Result<u32, String>,
    minute: Result<u32, String>,
    hourly: Result<u32, String>,
    event_log: Result<u32, String>,
    path_history: Result<u32, String>,
    probe_detail: Result<u32, String>,
    network_history: Result<u32, String>,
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
            path_history: whole(
                &inputs.path_history,
                "Route change history",
                &PATH_HISTORY_DAYS,
            ),
            probe_detail: whole(
                &inputs.probe_detail,
                "Reachability probe details",
                &PROBE_DETAIL_DAYS,
            ),
            network_history: whole(
                &inputs.network_history,
                "Network connection history",
                &NETWORK_HISTORY_DAYS,
            ),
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
            path_history_days: *self.path_history.as_ref().ok()?,
            probe_detail_days: *self.probe_detail.as_ref().ok()?,
            max_database_gb: *self.max_size.as_ref().ok()?,
            network_history_days: *self.network_history.as_ref().ok()?,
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
        || new.path_history_days < old.path_history_days
        || new.probe_detail_days < old.probe_detail_days
        || new.network_history_days < old.network_history_days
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
    compact: compact::State,
    /// From the service's latest reading; `None` until one arrived.
    capabilities: Option<Box<ResourceCapabilities>>,
    disk_setup: disk_setup::State,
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
            compact: compact::State::default(),
            capabilities: None,
            disk_setup: disk_setup::State::default(),
        }
    }
}

impl State {
    /// A confirmation, a running save or values not saved.
    pub fn blocks_restart(&self) -> bool {
        self.confirming
            || self.disk_setup.blocks_restart()
            || self.save.is_pending()
            || self
                .loaded
                .as_ref()
                .is_some_and(|loaded| self.inputs != Inputs::from_settings(&loaded.0, &loaded.1))
    }

    pub fn load(&mut self, client: &SettingsClient) -> Task<Message> {
        self.loading = true;
        let compaction = self.compact.load(client).map(Message::Compact);
        let setup = self.disk_setup.load(client).map(Message::DiskSetup);
        let capabilities = read_capabilities(client);
        let client = client.clone();
        let settings = Task::perform(
            async move {
                let storage = client.clone().storage().await?;
                let resources = client.resource_settings().await?;
                Ok(Box::new((storage, resources)))
            },
            Message::Loaded,
        );
        Task::batch([settings, capabilities, setup, compaction])
    }

    pub fn update(
        &mut self,
        message: Message,
        client: &SettingsClient,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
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
            Message::PathHistory(text) => self.edit(|i| i.path_history = text),
            Message::ProbeDetail(text) => self.edit(|i| i.probe_detail = text),
            Message::NetworkHistory(text) => self.edit(|i| i.network_history = text),
            Message::MaxSize(text) => self.edit(|i| i.max_size = text),
            Message::Sampling(text) => self.edit(|i| i.sampling = text),
            Message::ProcessHistory(on) => self.edit(|i| i.process_history = on),
            Message::DiskHealth(on) => self.edit(|i| i.disk_health = on),
            // A failed re-read keeps what was known.
            Message::Capabilities(capabilities) => {
                self.capabilities = capabilities.or_else(|| self.capabilities.take());
            }
            Message::DiskSetup(message) => {
                // The disk health problem is read along with the setup it follows.
                let capabilities = if matches!(message, disk_setup::Message::Tick) {
                    read_capabilities(client)
                } else {
                    Task::none()
                };
                let setup = self
                    .disk_setup
                    .update(message, client, ctx)
                    .map(Message::DiskSetup);
                return Task::batch([setup, capabilities]);
            }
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
            Message::Saved(report) => {
                let resources_saved = matches!(report.resources, Some(Ok(_)));
                self.saved(*report, ctx);
                if resources_saved {
                    return read_capabilities(client);
                }
            }
            Message::Compact(message) => {
                return self
                    .compact
                    .update(message, client, ctx)
                    .map(Message::Compact)
            }
        }
        Task::none()
    }

    /// Takes over each part the service saved and names the part it did not. The fields of a
    /// failed part keep what was typed, so Save can be pressed again.
    fn saved(&mut self, report: SaveReport, ctx: &mut AppCtx) {
        let SaveReport { storage, resources } = report;
        let both = storage.is_some() && resources.is_some();
        let (mut storage_failure, mut resources_failure) = (None, None);
        if let Some(loaded) = self.loaded.as_mut() {
            match storage {
                Some(Ok(saved)) => {
                    loaded.0 = saved;
                    self.inputs = Inputs {
                        sampling: std::mem::take(&mut self.inputs.sampling),
                        process_history: self.inputs.process_history,
                        disk_health: self.inputs.disk_health,
                        ..Inputs::from_settings(&saved, &loaded.1)
                    };
                }
                Some(Err(failure)) => storage_failure = Some(failure),
                None => {}
            }
            match resources {
                Some(Ok(saved)) => {
                    self.inputs.sampling = seconds_text(saved.sample_interval_ms);
                    self.inputs.process_history = saved.process_history_enabled;
                    self.inputs.disk_health = saved.smart_enabled;
                    loaded.1 = saved;
                }
                Some(Err(failure)) => resources_failure = Some(failure),
                None => {}
            }
        }
        for failure in storage_failure.iter().chain(&resources_failure) {
            tracing::warn!(error = %failure.message(), "saving data storage settings failed");
        }

        self.save = Save::Idle;
        match (storage_failure, resources_failure) {
            (None, None) => {
                self.save = Save::Done;
                if let Some(loaded) = &self.loaded {
                    self.inputs = Inputs::from_settings(&loaded.0, &loaded.1);
                }
            }
            (Some(storage), Some(resources)) if storage == resources => {
                ctx.toast_failure(SAVE_FAILED, &storage);
            }
            (storage, resources) => {
                if both && storage.is_none() {
                    ctx.toast(ToastOptions::success(HISTORY_SAVED));
                }
                if both && resources.is_none() {
                    ctx.toast(ToastOptions::success(READINGS_SAVED));
                }
                for (failure, title) in [(storage, HISTORY_FAILED), (resources, READINGS_FAILED)] {
                    if let Some(failure) = failure {
                        ctx.toast_failure(if both { title } else { SAVE_FAILED }, &failure);
                    }
                }
            }
        }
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
        let changed = storage != loaded.0 || self.resources_change(&loaded.1, ms).is_some();
        changed.then_some((storage, ms))
    }

    /// The resources settings to send, when the fields differ from `old`.
    fn resources_change(&self, old: &ResourceSettings, ms: u32) -> Option<ResourceSettings> {
        let mut new = old.clone();
        new.sample_interval_ms = ms;
        new.process_history_enabled = self.inputs.process_history;
        new.smart_enabled = self.inputs.disk_health;
        (new != *old).then_some(new)
    }

    /// `None` hides the switch: a system without disk health, or a service that does not say or
    /// is too old to read it. The problem is only reported while the switch is on.
    fn disk_health_switch(&self, connection: &ConnectionStatus) -> Option<Option<SmartProblem>> {
        let capabilities = self
            .capabilities
            .as_deref()
            .filter(|_| disk_health_supported(connection))?;
        let problem = capabilities.smart_problem;
        (capabilities.smart_available || problem.is_some())
            .then(|| problem.filter(|_| self.inputs.disk_health))
    }

    /// Focuses the disk health switch and scrolls it into view. Waits while what decides the
    /// switch is still on its way, and gives up where the switch is not offered.
    pub fn focus_disk_health<M: Send + 'static>(
        &self,
        connection: &ConnectionStatus,
    ) -> Progress<M> {
        let offered = self.disk_health_switch(connection).is_some();
        if !disk_health_supported(connection) || (self.capabilities.is_some() && !offered) {
            return Progress::done(Task::none());
        }
        // A disabled switch cannot take the focus.
        if !offered || !self.editable() {
            return Progress::waiting();
        }
        Progress::done(focus(DISK_HEALTH_SWITCH).chain(reveal_focused()))
    }

    fn start_save(&mut self, client: &SettingsClient) -> Task<Message> {
        let (Some((storage, ms)), Some(loaded)) = (self.pending_change(), self.loaded.as_ref())
        else {
            return Task::none();
        };
        let storage_change = (storage != loaded.0).then_some(storage);
        let resources_change = self.resources_change(&loaded.1, ms);
        self.save = Save::Pending;
        let client = client.clone();
        Task::perform(
            async move {
                let mut report = SaveReport::default();
                if let Some(storage) = storage_change {
                    report.storage = Some(client.clone().set_storage(storage).await);
                }
                if let Some(resources) = resources_change {
                    report.resources = Some(client.save_resource_settings(resources).await);
                }
                Box::new(report)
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
                    "How long events, alert history, software changes, reliability records and reachability incidents are listed.",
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
                "Route change history kept for (days)",
                range_help(
                    "How long route changes and the paths before them are listed.",
                    &PATH_HISTORY_DAYS,
                    "days",
                    defaults.path_history_days,
                ),
                &self.inputs.path_history,
                input(Message::PathHistory),
                checked.path_history.as_ref().err(),
                p,
            ))
            .push(storage_field(
                "Reachability probe details kept for (days)",
                range_help(
                    "How long each probe run and its hop-by-hop results are kept. Charts and the path view cannot show anything older. Route changes and incidents are kept separately.",
                    &PROBE_DETAIL_DAYS,
                    "days",
                    defaults.probe_detail_days,
                ),
                &self.inputs.probe_detail,
                input(Message::ProbeDetail),
                checked.probe_detail.as_ref().err(),
                p,
            ))
            .push(storage_field(
                "Network connection history kept for (days)",
                range_help(
                    "How far back the Network map timeline can be scrolled.",
                    &NETWORK_HISTORY_DAYS,
                    "days",
                    defaults.network_history_days,
                ),
                &self.inputs.network_history,
                input(Message::NetworkHistory),
                checked.network_history.as_ref().err(),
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
            ))
            .push({
                let label = "Record which apps use CPU, memory and disk";
                let toggle = if editable {
                    checkbox::labelled(&p, label, self.inputs.process_history, Message::ProcessHistory)
                } else {
                    checkbox::disabled(&p, self.inputs.process_history, Some(label.to_owned()))
                };
                column![
                    toggle,
                    hint(
                        "Feeds the per-app charts on the Resources History tab with one reading every 10 seconds. Turning it off stops new recording; what is stored ages out with the history windows above.",
                        p,
                    ),
                ]
                .spacing(4)
            });
        if let Some(problem) = self.disk_health_switch(ctx.connection) {
            let label = "Read disk health";
            let toggle = if editable {
                checkbox::labelled_with_id(
                    &p,
                    DISK_HEALTH_SWITCH,
                    label,
                    self.inputs.disk_health,
                    Message::DiskHealth,
                )
            } else {
                checkbox::disabled(&p, self.inputs.disk_health, Some(label.to_owned()))
            };
            let mut section = column![
                toggle,
                hint(
                    "Asks each disk every 10 minutes whether it is failing, without waking a sleeping disk. Results are listed per volume on the Resources Overview tab. Off by default.",
                    p,
                ),
            ]
            .spacing(4);
            if self.inputs.disk_health {
                section = section.push(self.disk_setup.view(problem, editable, p));
            }
            body = body.push(section);
        }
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

        let mut panels = column![panel("Data storage", body, p)].spacing(16);
        if let Some(database) = self.compact.view(ctx) {
            panels = panels.push(database.map(Message::Compact));
        }
        scroll_page_with_id(PAGE, panels, p)
    }

    fn disk_health_problem(&self) -> bool {
        self.capabilities
            .as_ref()
            .is_some_and(|capabilities| capabilities.smart_problem.is_some())
    }

    pub fn wants_disk_setup_poll(&self) -> bool {
        self.disk_setup.wants_poll(self.disk_health_problem())
    }

    pub fn subscription(&self) -> Subscription<Message> {
        self.disk_setup
            .subscription(self.disk_health_problem())
            .map(Message::DiskSetup)
    }

    /// The confirmation of the disk health setup, or that a shorter history deletes readings.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        let p = ctx.palette;
        if !self.confirming {
            let setup = self.disk_setup.dialog(p)?;
            return Some(setup.map(Message::DiskSetup));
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
        let dialog = Modal::new(
            modal::blank(),
            text("Shorter history deletes older readings at the next cleanup. This cannot be undone.")
                .size(13)
                .color(p.text),
            Message::CancelSave,
        )
        .title("Delete older history?")
        .footer(footer)
        .view(p);
        Some(dialog)
    }
}

fn read_capabilities(client: &SettingsClient) -> Task<Message> {
    Task::perform(client.clone().hardware(), |result| {
        Message::Capabilities(result.ok().map(|view| Box::new(view.capabilities)))
    })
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
impl State {
    /// Opens a dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self) -> Message {
        self.confirming = true;
        Message::CancelSave
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy;
    use crate::features::settings::testing;

    fn fixture() -> (tokio::runtime::Runtime, SettingsClient, AppCtx) {
        let (runtime, ctx) = testing::ctx();
        let client = SettingsClient::new(ctx.host.clone());
        (runtime, client, ctx)
    }

    fn loaded() -> Loaded {
        Box::new((StorageSettings::default(), ResourceSettings::default()))
    }

    /// A Save that changed only the history limits.
    fn history_saved(result: Result<StorageSettings, Failure>) -> Message {
        Message::Saved(Box::new(SaveReport {
            storage: Some(result),
            resources: None,
        }))
    }

    fn ready(client: &SettingsClient, ctx: &mut AppCtx) -> State {
        let mut state = State::default();
        let _ = state.update(Message::Loaded(Ok(loaded())), client, ctx);
        state
    }

    #[test]
    fn loading_fills_the_fields_from_the_service() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        let mut data = loaded();
        data.0.minute_history_days = 7;
        data.1.sample_interval_ms = 250;
        let _ = state.update(Message::Loaded(Ok(data)), &client, &mut ctx);
        assert_eq!(state.inputs.minute, "7");
        assert_eq!(state.inputs.sampling, "0.25");
        assert!(state.editable());
    }

    #[test]
    fn saving_a_longer_window_goes_straight_through_and_updates_the_loaded_values() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let _ = state.update(Message::Minute("60".into()), &client, &mut ctx);
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(!state.confirming);
        assert!(state.save.is_pending());

        let saved = StorageSettings {
            minute_history_days: 60,
            ..StorageSettings::default()
        };
        let _ = state.update(history_saved(Ok(saved)), &client, &mut ctx);
        assert_eq!(state.save, Save::Done);
        assert_eq!(state.loaded.as_ref().unwrap().0.minute_history_days, 60);
        assert!(state.pending_change().is_none());
    }

    #[test]
    fn saving_a_shorter_window_asks_first() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let _ = state.update(Message::Minute("7".into()), &client, &mut ctx);
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(state.confirming);
        assert!(!state.save.is_pending());

        let _ = state.update(Message::CancelSave, &client, &mut ctx);
        assert!(!state.confirming);
        assert!(!state.save.is_pending());

        let _ = state.update(Message::Save, &client, &mut ctx);
        let _ = state.update(Message::ConfirmSave, &client, &mut ctx);
        assert!(!state.confirming);
        assert!(state.save.is_pending());
    }

    #[test]
    fn a_smaller_size_cap_also_asks_first() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let _ = state.update(Message::MaxSize("2".into()), &client, &mut ctx);
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(state.confirming);
    }

    #[test]
    fn turning_per_app_recording_off_is_a_savable_change() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        assert!(state.inputs.process_history, "recording is on by default");
        assert!(state.pending_change().is_none());

        let _ = state.update(Message::ProcessHistory(false), &client, &mut ctx);
        assert!(state.pending_change().is_some());
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(!state.confirming);
        assert!(state.save.is_pending());

        let report = SaveReport {
            storage: None,
            resources: Some(Ok(ResourceSettings {
                process_history_enabled: false,
                ..ResourceSettings::default()
            })),
        };
        let _ = state.update(Message::Saved(Box::new(report)), &client, &mut ctx);
        assert!(!state.inputs.process_history);
        assert!(state.pending_change().is_none());
    }

    fn capabilities(available: bool, problem: Option<SmartProblem>) -> Message {
        Message::Capabilities(Some(Box::new(ResourceCapabilities {
            smart_available: available,
            smart_problem: problem,
            ..ResourceCapabilities::default()
        })))
    }

    #[test]
    fn the_disk_health_switch_is_hidden_where_there_is_no_disk_health() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        assert_eq!(state.disk_health_switch(&ctx.connection), None);
        // Windows, and a service too old to say.
        let _ = state.update(capabilities(false, None), &client, &mut ctx);
        assert_eq!(state.disk_health_switch(&ctx.connection), None);
        let _ = state.update(capabilities(true, None), &client, &mut ctx);
        assert_eq!(state.disk_health_switch(&ctx.connection), Some(None));
    }

    #[test]
    fn the_disk_health_switch_is_focused_once_it_is_offered_and_usable() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        let progress = |state: &State, ctx: &AppCtx| {
            let progress = state.focus_disk_health::<Message>(&ctx.connection);
            (progress.done, progress.task.units() > 0)
        };
        assert_eq!(
            progress(&state, &ctx),
            (false, false),
            "nothing has arrived"
        );
        let _ = state.update(capabilities(true, None), &client, &mut ctx);
        assert_eq!(
            progress(&state, &ctx),
            (false, false),
            "the switch is disabled"
        );
        let _ = state.update(Message::Loaded(Ok(loaded())), &client, &mut ctx);
        assert_eq!(progress(&state, &ctx), (true, true));
    }

    #[test]
    fn focusing_gives_up_where_the_disk_health_switch_is_not_offered() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let progress = |state: &State, ctx: &AppCtx| {
            let progress = state.focus_disk_health::<Message>(&ctx.connection);
            (progress.done, progress.task.units() > 0)
        };
        let _ = state.update(capabilities(false, None), &client, &mut ctx);
        assert_eq!(progress(&state, &ctx), (true, false));

        ctx.connection = ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "1.8.0".into(),
        };
        assert_eq!(progress(&State::default(), &ctx), (true, false), "too old");
    }

    #[test]
    fn a_disk_health_problem_is_reported_only_while_the_switch_is_on() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let missing = Some(SmartProblem::ToolMissing);
        let _ = state.update(capabilities(false, missing), &client, &mut ctx);
        assert_eq!(state.disk_health_switch(&ctx.connection), Some(None));
        let _ = state.update(Message::DiskHealth(true), &client, &mut ctx);
        assert_eq!(state.disk_health_switch(&ctx.connection), Some(missing));
    }

    #[test]
    fn the_disk_health_switch_is_hidden_for_a_service_too_old_for_it() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let _ = state.update(capabilities(true, None), &client, &mut ctx);
        for (version, shown) in [("1.8.0", None), ("1.9.0", Some(None))] {
            ctx.connection = ConnectionStatus::Connected {
                protocol_version: 1,
                agent_version: version.into(),
            };
            assert_eq!(
                state.disk_health_switch(&ctx.connection),
                shown,
                "{version}"
            );
        }
    }

    #[test]
    fn capabilities_are_read_again_after_a_save_and_while_a_setup_is_followed() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let saved = |resources| {
            Message::Saved(Box::new(SaveReport {
                storage: None,
                resources,
            }))
        };
        let ok = Some(Ok(ResourceSettings::default()));
        assert_eq!(state.update(saved(ok), &client, &mut ctx).units(), 1);
        let failed = Some(Err(Failure::Denied));
        assert_eq!(state.update(saved(failed), &client, &mut ctx).units(), 0);
        let tick = Message::DiskSetup(disk_setup::Message::Tick);
        assert_eq!(
            state.update(tick, &client, &mut ctx).units(),
            2,
            "the setup and the capabilities"
        );
    }

    #[test]
    fn a_failed_re_read_keeps_the_capabilities() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let _ = state.update(capabilities(true, None), &client, &mut ctx);
        let _ = state.update(Message::Capabilities(None), &client, &mut ctx);
        assert_eq!(state.disk_health_switch(&ctx.connection), Some(None));
    }

    #[test]
    fn each_disk_health_problem_has_a_text() {
        let texts = [
            SmartProblem::HelperMissing,
            SmartProblem::ToolMissing,
            SmartProblem::HelperFailed,
        ]
        .map(disk_setup::problem_text);
        assert!(texts.iter().all(|text| !text.is_empty()));
        assert!(texts[0] != texts[1] && texts[1] != texts[2] && texts[0] != texts[2]);
    }

    #[test]
    fn the_disk_health_switch_sends_the_setting() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let old = ResourceSettings::default();
        assert!(!state.inputs.disk_health, "disk health is off by default");
        let _ = state.update(Message::DiskHealth(true), &client, &mut ctx);
        let sent = state.resources_change(&old, old.sample_interval_ms);
        assert!(sent.is_some_and(|sent| sent.smart_enabled));
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(state.save.is_pending());
    }

    #[test]
    fn changing_only_the_reading_interval_needs_no_confirmation() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let _ = state.update(Message::Sampling("0.5".into()), &client, &mut ctx);
        assert_eq!(state.pending_change().map(|c| c.1), Some(500));
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(!state.confirming);
        assert!(state.save.is_pending());
    }

    #[test]
    fn invalid_values_cannot_be_saved_and_name_their_field() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let _ = state.update(Message::Detailed("0".into()), &client, &mut ctx);
        let _ = state.update(Message::EventLog("x".into()), &client, &mut ctx);
        let _ = state.update(Message::Sampling("0.1".into()), &client, &mut ctx);
        let checked = Checked::new(&state.inputs);
        assert_eq!(
            checked.detailed.unwrap_err(),
            "Detailed readings must be a whole number from 1 to 168."
        );
        assert!(checked.event_log.unwrap_err().starts_with("Event log"));
        assert!(checked.sampling.is_err());
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(!state.save.is_pending() && !state.confirming);
    }

    #[test]
    fn route_change_history_parses_validates_and_asks_before_shrinking() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        assert_eq!(state.inputs.path_history, "90");

        let _ = state.update(Message::PathHistory("6".into()), &client, &mut ctx);
        assert_eq!(
            Checked::new(&state.inputs).path_history.unwrap_err(),
            "Route change history must be a whole number from 7 to 365."
        );
        assert!(state.pending_change().is_none());

        let _ = state.update(Message::PathHistory("30".into()), &client, &mut ctx);
        assert_eq!(
            state.pending_change().map(|c| c.0.path_history_days),
            Some(30)
        );
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(state.confirming);

        let _ = state.update(Message::CancelSave, &client, &mut ctx);
        let _ = state.update(Message::PathHistory("120".into()), &client, &mut ctx);
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(!state.confirming);
        assert!(state.save.is_pending());
    }

    #[test]
    fn probe_details_parse_validate_and_ask_before_shrinking() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        assert_eq!(state.inputs.probe_detail, "30");

        let _ = state.update(Message::ProbeDetail("0".into()), &client, &mut ctx);
        assert_eq!(
            Checked::new(&state.inputs).probe_detail.unwrap_err(),
            "Reachability probe details must be a whole number from 1 to 365."
        );
        assert!(state.pending_change().is_none());

        let _ = state.update(Message::ProbeDetail("7".into()), &client, &mut ctx);
        assert_eq!(
            state.pending_change().map(|c| c.0.probe_detail_days),
            Some(7)
        );
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(state.confirming);

        let _ = state.update(Message::CancelSave, &client, &mut ctx);
        let _ = state.update(Message::ProbeDetail("60".into()), &client, &mut ctx);
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(!state.confirming);
        assert!(state.save.is_pending());
    }

    #[test]
    fn network_history_parses_validates_and_asks_before_shrinking() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        assert_eq!(state.inputs.network_history, "14");

        let _ = state.update(Message::NetworkHistory("91".into()), &client, &mut ctx);
        assert_eq!(
            Checked::new(&state.inputs).network_history.unwrap_err(),
            "Network connection history must be a whole number from 1 to 90."
        );
        assert!(state.pending_change().is_none());

        let _ = state.update(Message::NetworkHistory("7".into()), &client, &mut ctx);
        assert_eq!(
            state.pending_change().map(|c| c.0.network_history_days),
            Some(7)
        );
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(state.confirming);

        let _ = state.update(Message::CancelSave, &client, &mut ctx);
        let _ = state.update(Message::NetworkHistory("30".into()), &client, &mut ctx);
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(!state.confirming);
        assert!(state.save.is_pending());
    }

    #[test]
    fn shrinks_only_when_network_history_gets_shorter() {
        let old = StorageSettings::default();
        let shorter = StorageSettings {
            network_history_days: 7,
            ..old
        };
        let longer = StorageSettings {
            network_history_days: 60,
            ..old
        };
        assert!(shrinks(&old, &shorter));
        assert!(!shrinks(&old, &longer));
    }

    #[test]
    fn shrinks_only_when_probe_details_get_shorter() {
        let old = StorageSettings::default();
        let shorter = StorageSettings {
            probe_detail_days: 7,
            ..old
        };
        let longer = StorageSettings {
            probe_detail_days: 365,
            ..old
        };
        assert!(shrinks(&old, &shorter));
        assert!(!shrinks(&old, &longer));
    }

    #[test]
    fn shrinks_only_when_route_history_gets_shorter() {
        let old = StorageSettings::default();
        let shorter = StorageSettings {
            path_history_days: 30,
            ..old
        };
        let longer = StorageSettings {
            path_history_days: 365,
            ..old
        };
        assert!(shrinks(&old, &shorter));
        assert!(!shrinks(&old, &longer));
    }

    #[test]
    fn misordered_windows_are_refused() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let _ = state.update(Message::Hourly("30".into()), &client, &mut ctx);
        let _ = state.update(Message::Minute("60".into()), &client, &mut ctx);
        assert_eq!(Checked::new(&state.inputs).order, Some(ORDER));
        assert!(state.pending_change().is_none());
    }

    #[test]
    fn a_denied_save_toasts_the_permission_text_with_the_elevation_action() {
        let (_rt, client, mut ctx) = fixture();
        ctx.can_request_elevation = true;
        let mut state = ready(&client, &mut ctx);
        let _ = state.update(Message::Minute("60".into()), &client, &mut ctx);
        let _ = state.update(Message::Save, &client, &mut ctx);
        let _ = state.update(history_saved(Err(Failure::Denied)), &client, &mut ctx);
        assert_eq!(state.save, Save::Idle);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(SAVE_FAILED));
        assert_eq!(toasts[0].message, copy::permission_denied());
        assert!(toasts[0].action.is_some());
        assert_eq!(state.loaded.as_ref().unwrap().0.minute_history_days, 14);
    }

    #[test]
    fn other_failures_toast_without_the_elevation_action() {
        let (_rt, client, mut ctx) = fixture();
        ctx.can_request_elevation = true;
        let mut state = ready(&client, &mut ctx);
        let failed = Failure::Failed("serde: missing field".into());
        let _ = state.update(history_saved(Err(failed.clone())), &client, &mut ctx);
        assert_eq!(state.save, Save::Idle);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].message, failed.message());
        assert!(toasts[0].action.is_none());
    }

    #[test]
    fn a_partly_failed_save_is_reported_per_part() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        let _ = state.update(Message::Minute("60".into()), &client, &mut ctx);
        let _ = state.update(Message::Sampling("2".into()), &client, &mut ctx);
        let report = SaveReport {
            storage: Some(Ok(StorageSettings {
                minute_history_days: 60,
                ..StorageSettings::default()
            })),
            resources: Some(Err(Failure::Denied)),
        };
        let _ = state.update(Message::Saved(Box::new(report)), &client, &mut ctx);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 2);
        assert_eq!(toasts[0].message, HISTORY_SAVED);
        assert_eq!(toasts[1].title.as_deref(), Some(READINGS_FAILED));
        assert_eq!(state.loaded.as_ref().unwrap().0.minute_history_days, 60);
        assert_eq!(
            state.inputs.sampling, "2",
            "the failed part keeps its input"
        );
        assert_eq!(state.pending_change().map(|c| c.1), Some(2000));
    }

    #[test]
    fn without_the_service_the_fields_are_disabled() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        let unreachable = Failure::NotConnected;
        let _ = state.update(Message::Loaded(Err(unreachable)), &client, &mut ctx);
        assert!(!state.editable());
        assert_eq!(state.load_problem.as_deref(), Some(copy::NOT_CONNECTED));
        let _ = state.update(Message::Minute("60".into()), &client, &mut ctx);
        let _ = state.update(Message::Save, &client, &mut ctx);
        assert!(!state.save.is_pending());
    }

    #[test]
    fn a_connected_service_that_cannot_answer_is_not_called_disconnected() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        let refused = Failure::Failed("unknown variant `Storage`".into());
        let _ = state.update(Message::Loaded(Err(refused)), &client, &mut ctx);
        assert!(!state.editable());
        assert_eq!(state.load_problem.as_deref(), Some(LOAD_FAILED));
        let _ = state.update(Message::Loaded(Ok(loaded())), &client, &mut ctx);
        assert!(state.editable());
        assert_eq!(state.load_problem, None);
    }

    #[test]
    fn an_unchanged_form_has_nothing_to_save() {
        let (_rt, client, mut ctx) = fixture();
        assert!(ready(&client, &mut ctx).pending_change().is_none());
    }

    #[test]
    fn sampling_converts_between_seconds_and_milliseconds() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = ready(&client, &mut ctx);
        assert_eq!(state.inputs.sampling, "1");
        let _ = state.update(Message::Sampling("2.5".into()), &client, &mut ctx);
        assert_eq!(state.pending_change().map(|c| c.1), Some(2500));
        assert_eq!(seconds_text(2500), "2.5");
    }
}
