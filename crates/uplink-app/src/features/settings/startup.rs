//! OS tab: launch at login and whether it shows the window, running as administrator, close to tray, the tray and notification
//! click target, and resetting saved preferences.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Task};
use uplink_core::build_identity::BuildIdentity;
use uplink_core::flatpak::Flatpak;
use uplink_host::hostlog::HostLog;
use uplink_host::portal::{Portal, PortalError};
use uplink_host::tray_extension::{InstallOutcome, TrayHost, TrayHostState};

use super::form::{action, choices, error_line, hint, panel, scroll_page, setting_row, switch};
use crate::config::{keys, ClickTarget, ConfigStore, UiConfig};
use crate::kit::badge::{Badge, Tone};
use crate::kit::modal::{self, Modal};
use crate::kit::toast::{ToastActionKind, ToastOptions};
use crate::platform::autostart::{
    LaunchAtLogin, LoginEntries, LoginMechanism, LoginPlan, PendingTask,
};
use crate::platform::elevation::AdminAccess;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::startup::AUTOSTART_ARG;
use crate::theme::ButtonKind;

const AUTOSTART_FAILED: &str = "Could not change launch at sign-in";
const AUTOSTART_UPDATE_FAILED: &str =
    "The sign-in entry could not be updated. Check that your account may change startup apps, then try again.";
const SIGN_IN_ELEVATED: &str = "Starting as administrator at sign-in";
const TURN_OFF_NEEDS_ADMIN: &str = "Arcane Uplink starts as administrator at sign-in, so turning \
                                    this off needs administrator rights.";
const CREATE_WAITS: &str = "Until Arcane Uplink runs as administrator once, Windows asks for \
                            administrator rights when it starts at sign-in.";
const DELETE_WAITS: &str = "Arcane Uplink keeps starting as administrator at sign-in until it \
                            runs as administrator once more.";
const DEV_BUILD_SIGN_IN: &str =
    "This is a development build, so it never starts at sign-in and leaves \
                                 the installed app's setting alone.";
const PORTAL_REASON: &str = "Start Arcane Uplink in the tray when you sign in.";
/// The command of the app inside its sandbox; the desktop wraps it in `flatpak run`.
const PORTAL_COMMAND: &str = "uplink-ui";
const PORTAL_DENIED: &str = "The system did not allow Arcane Uplink to start at sign-in. Allow it \
                             in your system settings, then try again.";
const PORTAL_MISSING: &str =
    "This desktop does not support start at sign-in for Flatpak apps. Add Arcane Uplink in your \
     system's startup settings if it has them.";
const PORTAL_SILENT: &str = "The system did not answer. Try again.";
const PORTAL_NOTE: &str = "A change made to this in your system settings is not shown here.";
const MANUAL_EXTENSION: &str =
    "GNOME needs the \"AppIndicator and KStatusNotifierItem Support\" extension to show the tray \
     icon. The Flatpak app cannot install it. Install it with Extension Manager or from \
     extensions.gnome.org.";

#[derive(Debug, Clone)]
pub enum Message {
    Autostart(bool),
    /// The desktop's answer to a Flatpak's request: what was asked, then whether the app now
    /// starts at sign-in.
    AutostartAnswered(bool, Result<bool, PortalError>),
    ShowWindowAtSignIn(bool),
    RunElevated(bool),
    TrayVisibleConfirmed(bool),
    CloseToTray(bool),
    InstallExtension,
    ExtensionInstalled(InstallOutcome),
    HostDetected(TrayHostState),
    ClickTarget(ClickTarget),
    /// The sign-in entries as read, and how many changes had started when the read did.
    EntriesRead(u64, Result<LoginEntries, String>),
    /// A change of the sign-in entries finished; `true` for the one made at start.
    LoginSynced(bool, LoginSync),
    AskClear,
    CancelClear,
    ConfirmClear,
}

/// The operating system's launch-at-sign-in entries: the per-user login entry and, for a
/// Windows administrator, the task that starts the app elevated.
pub trait LoginItem: Send + Sync {
    fn entries(&self) -> Result<LoginEntries, String>;
    fn set_run_entry(&self, enabled: bool) -> Result<(), String>;
    /// Creates or deletes the sign-in task; fails unless the process is elevated.
    fn set_task(&self, enabled: bool) -> Result<(), String>;
}

impl LoginItem for LaunchAtLogin {
    fn entries(&self) -> Result<LoginEntries, String> {
        LaunchAtLogin::entries(self).map_err(|e| e.to_string())
    }

    fn set_run_entry(&self, enabled: bool) -> Result<(), String> {
        LaunchAtLogin::set_run_entry(self, enabled).map_err(|e| e.to_string())
    }

    fn set_task(&self, enabled: bool) -> Result<(), String> {
        LaunchAtLogin::set_task(self, enabled).map_err(|e| e.to_string())
    }
}

/// Stands in for the real entries in development builds and unit tests, which must never read or
/// change them: the entries carry fixed names an installed app uses.
struct Detached;

impl LoginItem for Detached {
    fn entries(&self) -> Result<LoginEntries, String> {
        Ok(LoginEntries::default())
    }

    fn set_run_entry(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    fn set_task(&self, _enabled: bool) -> Result<(), String> {
        Err("not available".into())
    }
}

/// Applies `plan` in its order, stopping at the first failure.
fn apply_plan(login: &dyn LoginItem, plan: &LoginPlan) -> Result<(), String> {
    if plan.enable_run_entry {
        login.set_run_entry(true)?;
    }
    if plan.create_task {
        login.set_task(true)?;
    }
    if plan.delete_task {
        login.set_task(false)?;
    }
    if plan.disable_run_entry {
        login.set_run_entry(false)?;
    }
    Ok(())
}

/// What bringing the sign-in entries in line did.
#[derive(Debug, Clone, Default)]
pub struct LoginSync {
    enabled: bool,
    changed: bool,
    pending: Option<PendingTask>,
    error: Option<String>,
    /// The entries afterwards, or why they could not be read.
    entries: Option<Result<LoginEntries, String>>,
}

impl LoginSync {
    fn failed(error: String) -> Self {
        Self {
            entries: Some(Err(error.clone())),
            error: Some(error),
            ..Self::default()
        }
    }

    /// Brings the entries in line with `wanted` (or, for `None`, with whether launch at sign-in
    /// is on now) and the "always run as administrator" setting. Blocks while it does.
    fn run(
        login: &dyn LoginItem,
        wanted: Option<bool>,
        run_elevated: bool,
        admin: AdminAccess,
    ) -> Self {
        let current = match login.entries() {
            Ok(current) => current,
            Err(error) => return Self::failed(error),
        };
        let enabled = wanted.unwrap_or(current.enabled());
        let plan = plan(current, enabled, run_elevated, admin);
        let applied = apply_plan(login, &plan);
        Self {
            enabled,
            changed: !plan.is_noop(),
            pending: plan.pending,
            entries: match &applied {
                Ok(()) => Some(Ok(plan.outcome(current))),
                Err(_) => Some(login.entries()),
            },
            error: applied.err(),
        }
    }
}

fn plan(current: LoginEntries, enabled: bool, run_elevated: bool, admin: AdminAccess) -> LoginPlan {
    LoginPlan::new(
        current,
        enabled,
        LoginMechanism::for_setting(run_elevated, admin),
        admin == AdminAccess::Elevated,
    )
}

/// Runs `job` on a blocking thread, since reading or changing the sign-in task starts a process.
fn off_thread<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(Result<T, String>) -> Message + Send + 'static,
) -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(job)
                .await
                .map_err(|e| e.to_string())
        },
        done,
    )
}

pub struct State {
    login: Result<Arc<dyn LoginItem>, String>,
    /// Launch at sign-in cannot be turned on because this is a development build.
    dev_build: bool,
    admin: AdminAccess,
    /// Inside a Flatpak: sign-in start goes through the desktop portal and the tray extension
    /// cannot be installed.
    sandboxed: bool,
    /// A sign-in change is waiting for the desktop (a Flatpak) or the operating system.
    autostart_pending: bool,
    /// Counts the changes started, so that a read begun before one is not shown after it.
    login_changes: u64,
    entries: Option<LoginEntries>,
    autostart: Option<bool>,
    autostart_error: Option<String>,
    tray_created: bool,
    tray_host: TrayHostState,
    installing: bool,
    install_result: Option<InstallOutcome>,
    close_to_tray: bool,
    confirm_clear: bool,
    clear_result: Option<Result<Option<PathBuf>, String>>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("autostart", &self.autostart)
            .field("tray_created", &self.tray_created)
            .field("close_to_tray", &self.close_to_tray)
            .field("confirm_clear", &self.confirm_clear)
            .finish_non_exhaustive()
    }
}

impl State {
    /// A confirmation, an extension install or a sign-in request.
    pub fn blocks_restart(&self) -> bool {
        self.confirm_clear || self.installing || self.autostart_pending
    }

    pub fn new(ctx: &AppCtx) -> Self {
        let admin = AdminAccess::current();
        if cfg!(test) {
            return Self::with_login(Ok(Arc::new(Detached)), admin, ctx);
        }
        let mut state = if Flatpak::is_active() {
            Self::for_flatpak(admin, ctx)
        } else if BuildIdentity::current().is_dev() {
            Self::for_dev_build(admin, ctx)
        } else {
            let login = LaunchAtLogin::new(admin.offers_run_elevated())
                .map(|a| Arc::new(a) as Arc<dyn LoginItem>)
                .map_err(|e| e.to_string());
            Self::with_login(login, admin, ctx)
        };
        if TrayHost::is_gnome() {
            state.tray_host = TrayHostState::GnomeWithHost;
        }
        state
    }

    fn for_dev_build(admin: AdminAccess, ctx: &AppCtx) -> Self {
        Self {
            dev_build: true,
            ..Self::with_login(Ok(Arc::new(Detached)), admin, ctx)
        }
    }

    /// A login entry written in the sandbox never runs, so none is read or written.
    fn for_flatpak(admin: AdminAccess, ctx: &AppCtx) -> Self {
        let mut state = Self {
            sandboxed: true,
            dev_build: BuildIdentity::current().is_dev(),
            ..Self::with_login(Ok(Arc::new(Detached)), admin, ctx)
        };
        state.refresh_local(ctx);
        state
    }

    fn with_login(
        login: Result<Arc<dyn LoginItem>, String>,
        admin: AdminAccess,
        ctx: &AppCtx,
    ) -> Self {
        let mut state = Self {
            login,
            dev_build: false,
            admin,
            sandboxed: false,
            autostart_pending: false,
            login_changes: 0,
            entries: None,
            autostart: None,
            autostart_error: None,
            tray_created: false,
            tray_host: TrayHostState::NotGnome,
            installing: false,
            install_result: None,
            close_to_tray: false,
            confirm_clear: false,
            clear_result: None,
        };
        if let Err(error) = &state.login {
            state.autostart_error = Some(error.clone());
        }
        state.refresh_local(ctx);
        state
    }

    /// Re-reads what lives outside the UI config: the login entry and the tray.
    pub fn refresh(&mut self, ctx: &AppCtx) -> Task<Message> {
        self.refresh_local(ctx);
        if self.sandboxed || self.autostart_pending {
            return Task::none();
        }
        let login = match &self.login {
            Ok(login) => Arc::clone(login),
            Err(error) => {
                self.autostart_error = Some(error.clone());
                return Task::none();
            }
        };
        let changes = self.login_changes;
        off_thread(
            move || login.entries(),
            move |read| Message::EntriesRead(changes, read.and_then(|entries| entries)),
        )
    }

    /// The part of [`Self::refresh`] that answers at once.
    fn refresh_local(&mut self, ctx: &AppCtx) {
        self.tray_created = ctx.tray.created();
        self.close_to_tray = ctx
            .tray_settings
            .as_ref()
            .is_some_and(|store| store.requested());
        if self.sandboxed {
            self.set_entries(LoginEntries {
                run_entry: ctx.ui.ui_state_bool(keys::STARTUP_PORTAL_AUTOSTART, false),
                task: false,
            });
        }
    }

    /// Looks for a tray host on the session bus; GNOME is assumed to have one until it answers.
    pub fn detect_tray_host(&self) -> Task<Message> {
        if self.tray_host.is_gnome() {
            Task::perform(TrayHost::detect(), Message::HostDetected)
        } else {
            Task::none()
        }
    }

    /// Whether the page asks the user to confirm they can see the tray icon.
    fn asks_confirmation(&self) -> bool {
        self.tray_created && self.tray_host.is_gnome()
    }

    /// Whether the page offers to install the tray extension.
    fn offers_install(&self) -> bool {
        !self.sandboxed && self.tray_created && self.tray_host.extension_needed()
    }

    /// Whether the page tells the user to install the tray extension themselves.
    fn asks_manual_install(&self) -> bool {
        self.sandboxed && self.tray_created && self.tray_host.extension_needed()
    }

    /// Whether the tray icon is known to be visible: always, except on GNOME where the user
    /// confirms it because the icon can exist with no host to show it.
    fn icon_confirmed(&self, confirmed_by_user: bool) -> bool {
        !self.tray_host.is_gnome() || confirmed_by_user
    }

    fn set_entries(&mut self, entries: LoginEntries) {
        self.entries = Some(entries);
        self.autostart = Some(entries.enabled());
        self.autostart_error = None;
    }

    fn show_entries(&mut self, entries: Result<LoginEntries, String>) {
        match entries {
            Ok(entries) => self.set_entries(entries),
            Err(error) => self.autostart_error = Some(error),
        }
    }

    /// Completes a sign-in change an unelevated instance had to leave, once this one can.
    pub fn start(&mut self, run_elevated: bool) -> Task<Message> {
        self.sync_login(None, run_elevated, true)
    }

    /// Starts [`LoginSync::run`]; one at a time, the controls that ask for one wait for it.
    fn sync_login(
        &mut self,
        wanted: Option<bool>,
        run_elevated: bool,
        at_start: bool,
    ) -> Task<Message> {
        if self.sandboxed || self.autostart_pending {
            return Task::none();
        }
        let login = match &self.login {
            Ok(login) => Arc::clone(login),
            Err(error) => {
                let failed = LoginSync::failed(error.clone());
                return Task::done(Message::LoginSynced(at_start, failed));
            }
        };
        self.autostart_pending = true;
        self.login_changes += 1;
        let admin = self.admin;
        off_thread(
            move || LoginSync::run(login.as_ref(), wanted, run_elevated, admin),
            move |sync| Message::LoginSynced(at_start, sync.unwrap_or_else(LoginSync::failed)),
        )
    }

    fn login_synced(&mut self, at_start: bool, sync: LoginSync, ctx: &mut AppCtx) {
        self.autostart_pending = false;
        if let Some(entries) = sync.entries {
            self.show_entries(entries);
        }
        if at_start {
            if let Some(error) = &sync.error {
                HostLog::record(format_args!(
                    "autostart: could not update the sign-in entries ({error})"
                ));
            } else if sync.changed {
                HostLog::record(format_args!(
                    "autostart: sign-in entries now {:?}",
                    self.entries
                ));
            }
            return;
        }
        if let Some(error) = sync.error {
            tracing::warn!(%error, "could not update the launch at sign-in entries");
            ctx.toast(ToastOptions::error(AUTOSTART_UPDATE_FAILED).title(AUTOSTART_FAILED));
            return;
        }
        let options = match sync.pending {
            None => return,
            Some(PendingTask::Delete) if !sync.enabled => {
                ToastOptions::error(TURN_OFF_NEEDS_ADMIN).title(AUTOSTART_FAILED)
            }
            Some(PendingTask::Delete) => ToastOptions::info(DELETE_WAITS).title(SIGN_IN_ELEVATED),
            Some(PendingTask::Create) => ToastOptions::info(CREATE_WAITS).title(SIGN_IN_ELEVATED),
        };
        ctx.toast(if ctx.can_request_elevation {
            options.action("Run as administrator", ToastActionKind::RunAsAdministrator)
        } else {
            options
        });
    }

    /// The sign-in task change waiting for an elevated process, if any.
    fn pending_task(&self, run_elevated: bool) -> Option<PendingTask> {
        let entries = self.entries?;
        plan(entries, entries.enabled(), run_elevated, self.admin).pending
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Autostart(enabled) => {
                self.autostart_error = None;
                if self.dev_build {
                    ctx.toast(ToastOptions::info(DEV_BUILD_SIGN_IN).title(AUTOSTART_FAILED));
                    return Task::none();
                }
                if self.sandboxed {
                    return self.request_autostart(enabled);
                }
                return self.sync_login(Some(enabled), ctx.ui.run_elevated, false);
            }
            Message::AutostartAnswered(wanted, answer) => {
                self.autostart_answered(wanted, answer, ctx);
            }
            Message::ShowWindowAtSignIn(show) => {
                if self.starts_at_sign_in() {
                    ctx.update_config(|c| c.show_window_at_sign_in = show);
                }
            }
            Message::RunElevated(enabled) => {
                if self.offers_run_elevated() && !self.autostart_pending {
                    ctx.update_config(|c| c.run_elevated = enabled);
                    return self.sync_login(None, enabled, false);
                }
            }
            Message::TrayVisibleConfirmed(confirmed) => {
                ctx.update_config(|c| c.tray_visible_confirmed = confirmed);
                // Without a confirmed icon, closing to the tray could strand the window.
                if !confirmed {
                    self.set_close_to_tray(false, ctx);
                }
            }
            Message::CloseToTray(enabled) => {
                if self.icon_confirmed(ctx.ui.tray_visible_confirmed) && self.tray_created {
                    self.set_close_to_tray(enabled, ctx);
                }
            }
            Message::InstallExtension => {
                if self.installing || !self.offers_install() {
                    return Task::none();
                }
                self.installing = true;
                self.install_result = None;
                return Task::perform(TrayHost::install(), Message::ExtensionInstalled);
            }
            Message::ExtensionInstalled(outcome) => {
                self.installing = false;
                if let InstallOutcome::Failed(detail) | InstallOutcome::Blocked(detail) = &outcome {
                    HostLog::record(format_args!("tray extension: install failed ({detail})"));
                }
                self.install_result = Some(outcome);
                return self.detect_tray_host();
            }
            Message::HostDetected(state) => self.tray_host = state,
            Message::ClickTarget(target) => ctx.update_config(|c| c.click_target = target),
            Message::EntriesRead(changes, entries) => {
                if changes == self.login_changes && !self.autostart_pending {
                    self.show_entries(entries);
                }
            }
            Message::LoginSynced(at_start, sync) => self.login_synced(at_start, sync, ctx),
            Message::AskClear => {
                self.clear_result = None;
                self.confirm_clear = true;
            }
            Message::CancelClear => self.confirm_clear = false,
            Message::ConfirmClear => {
                if self.autostart_pending {
                    return Task::none();
                }
                self.confirm_clear = false;
                self.clear_result = Some(self.clear_preferences(ctx));
                // The reset turns "always run as administrator" off, which retires the sign-in
                // task.
                if self.clear_result.as_ref().is_some_and(Result::is_ok) {
                    return self.sync_login(None, ctx.ui.run_elevated, false);
                }
            }
        }
        Task::none()
    }

    fn request_autostart(&mut self, enabled: bool) -> Task<Message> {
        if self.autostart_pending {
            return Task::none();
        }
        self.autostart_pending = true;
        Task::perform(
            async move {
                let command = [PORTAL_COMMAND, AUTOSTART_ARG];
                Portal::request_autostart(enabled, &command, PORTAL_REASON).await
            },
            move |answer| Message::AutostartAnswered(enabled, answer),
        )
    }

    /// Records what the desktop did; an error leaves the switch as it was.
    fn autostart_answered(
        &mut self,
        wanted: bool,
        answer: Result<bool, PortalError>,
        ctx: &mut AppCtx,
    ) {
        self.autostart_pending = false;
        let message = match answer {
            Ok(starts) => {
                ctx.update_config(|c| {
                    c.set_ui_state_bool(keys::STARTUP_PORTAL_AUTOSTART, starts, false);
                });
                self.set_entries(LoginEntries {
                    run_entry: starts,
                    task: false,
                });
                if starts || !wanted {
                    return;
                }
                PORTAL_DENIED
            }
            Err(error) => {
                HostLog::record(format_args!(
                    "autostart: the portal request failed ({error})"
                ));
                match error {
                    PortalError::Denied => PORTAL_DENIED,
                    PortalError::NoPortal => PORTAL_MISSING,
                    PortalError::Timeout => PORTAL_SILENT,
                    PortalError::Failed(_) => AUTOSTART_UPDATE_FAILED,
                }
            }
        };
        ctx.toast(ToastOptions::error(message).title(AUTOSTART_FAILED));
    }

    fn starts_at_sign_in(&self) -> bool {
        self.autostart == Some(true)
    }

    /// Whether the page shows "Always run as administrator".
    pub fn offers_run_elevated(&self) -> bool {
        self.admin.offers_run_elevated()
    }

    fn set_close_to_tray(&mut self, enabled: bool, ctx: &AppCtx) {
        if let Some(store) = &ctx.tray_settings {
            self.close_to_tray = store.set_requested(enabled);
        }
    }

    /// Resets the UI preferences and the close-to-tray choice. The previous `ui.json` is kept
    /// beside it so nothing is lost; returns where.
    fn clear_preferences(&mut self, ctx: &mut AppCtx) -> Result<Option<PathBuf>, String> {
        ctx.config.flush();
        let backup = match ConfigStore::default_location() {
            Some(store) => backup_file(store.path(), unix_seconds()).map_err(|e| e.to_string())?,
            None => None,
        };
        reset_ui_config(ctx);
        ctx.config.flush();
        self.set_close_to_tray(false, ctx);
        if let Some(cache) =
            crate::features::resources::storage::cache::StorageCache::for_current_user()
        {
            if let Err(error) = cache.clear_all() {
                tracing::warn!(%error, "saved storage scans not cleared");
            }
        }
        Ok(backup)
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let mut login = column![
            switch(
                "Start Arcane Uplink when I sign in",
                self.autostart.unwrap_or(false),
                (self.autostart.is_some() && !self.autostart_pending).then_some(Message::Autostart),
                p,
            ),
            switch(
                "Show the window when it starts at sign-in",
                ctx.config.show_window_at_sign_in,
                self.starts_at_sign_in()
                    .then_some(Message::ShowWindowAtSignIn),
                p,
            ),
        ]
        .spacing(6);
        if self.sandboxed {
            login = login.push(hint(PORTAL_NOTE, p));
        }
        if let Some(error) = &self.autostart_error {
            login = login.push(Badge::new(error.clone()).tone(Tone::Danger).view(p));
        }

        let target = choices(
            &[
                (ClickTarget::Events, "Events"),
                (ClickTarget::Overview, "Overview"),
                (ClickTarget::Alerts, "Alerts"),
                (ClickTarget::LastView, "Last page I viewed"),
            ],
            ctx.config.click_target,
            Message::ClickTarget,
            p,
        );
        let click = setting_row(
            "When I click the tray icon or a notification, open",
            "The page that opens. \"Last page I viewed\" reopens the page you were on.",
            target,
            p,
        );

        let mut clear = column![
            hint(
                "Reset your theme, window and display options, home location and tray choice to \
                 their defaults if something looks wrong and you want a clean slate.",
                p,
            ),
            row![action(
                "Reset preferences...",
                Some(Message::AskClear),
                ButtonKind::Danger,
                p
            )],
        ]
        .spacing(10);
        match &self.clear_result {
            Some(Ok(backup)) => {
                clear = clear.push(Badge::new("Preferences reset").tone(Tone::Success).view(p));
                if let Some(path) = backup {
                    clear = clear.push(hint(format!("Backup saved to {}", path.display()), p));
                }
            }
            Some(Err(error)) => clear = clear.push(error_line(error.as_str(), p)),
            None => {}
        }

        let mut panels = column![panel("Startup", login, p)].spacing(16);
        if self.offers_run_elevated() {
            panels = panels.push(panel("Administrator rights", self.admin_body(ctx, p), p));
        }
        scroll_page(
            panels
                .push(panel("Tray icon", self.tray_body(ctx, p), p))
                .push(panel(
                    "When I click the tray icon or a notification",
                    click,
                    p,
                ))
                .push(panel("Reset preferences", clear, p)),
            p,
        )
    }

    /// The confirmation of a preferences reset.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        if !self.confirm_clear {
            return None;
        }
        let p = ctx.palette;
        let footer = row![
            action("Cancel", Some(Message::CancelClear), ButtonKind::Ghost, p),
            action(
                "Reset preferences",
                (!self.autostart_pending).then_some(Message::ConfirmClear),
                ButtonKind::Danger,
                p
            ),
        ]
        .spacing(8);
        let dialog = Modal::new(
            modal::blank(),
            column![
                text(
                    "This resets your theme, window and display options, home location and tray \
                     choice to their defaults and removes saved Storage scans. A backup copy of your current preferences is \
                     saved first. Your alerts, history and service settings are not affected."
                )
                .size(13)
                .color(p.text),
                text("The change applies immediately.")
                    .size(13)
                    .color(p.text_secondary),
            ]
            .spacing(8),
            Message::CancelClear,
        )
        .title("Reset saved preferences?")
        .footer(footer)
        .view(p);
        Some(dialog)
    }

    fn admin_body<'a>(&'a self, ctx: &ViewCtx, p: crate::theme::Palette) -> Element<'a, Message> {
        let on = ctx.config.run_elevated;
        let mut body = column![
            switch(
                "Always run as administrator",
                on,
                (!self.autostart_pending).then_some(Message::RunElevated),
                p,
            ),
            hint(
                "Arcane Uplink asks Windows for administrator rights each time you open it, so \
                 changes that need them work without a \"Run as administrator\" prompt. When it \
                 starts at sign-in it gets them without asking. Everything the app does, such as \
                 file dialogs and exports, then also runs as administrator.",
                p,
            ),
        ]
        .spacing(10);
        let running = self.admin == AdminAccess::Elevated;
        if running {
            body = body.push(
                Badge::new("Running as administrator")
                    .tone(Tone::Info)
                    .view(p),
            );
        }
        if running != on {
            let note = if on {
                "Restart Arcane Uplink to run it as administrator."
            } else {
                "Arcane Uplink keeps administrator rights until it restarts."
            };
            body = body.push(hint(note, p));
        }
        match self.pending_task(on) {
            Some(PendingTask::Create) => body = body.push(hint(CREATE_WAITS, p)),
            Some(PendingTask::Delete) => body = body.push(hint(DELETE_WAITS, p)),
            None => {}
        }
        body.align_x(Alignment::Start).into()
    }

    fn tray_body<'a>(&'a self, ctx: &ViewCtx, p: crate::theme::Palette) -> Element<'a, Message> {
        if !self.tray_created {
            return column![
                Badge::new("No tray icon available")
                    .tone(Tone::Warning)
                    .view(p),
                hint(
                    "No tray icon is available on this system, so closing the window quits \
                     Arcane Uplink.",
                    p,
                ),
            ]
            .spacing(8)
            .into();
        }
        let confirmed = self.icon_confirmed(ctx.config.tray_visible_confirmed);
        let mut body = column![].spacing(10).align_x(Alignment::Start);
        if self.asks_confirmation() {
            if self.offers_install() {
                body = body.push(self.install_controls(p));
            } else if self.asks_manual_install() {
                body = body
                    .push(
                        Badge::new("Tray extension not found")
                            .tone(Tone::Warning)
                            .view(p),
                    )
                    .push(hint(MANUAL_EXTENSION, p));
            }
            body = body
                .push(switch(
                    "I can see the tray icon",
                    ctx.config.tray_visible_confirmed,
                    Some(Message::TrayVisibleConfirmed),
                    p,
                ))
                .push(hint(
                    "GNOME does not show tray icons by itself. Turn this on only after you can \
                     see the Arcane Uplink icon in the top bar. If you cannot see it, keep the \
                     setting below off or the window may be hard to reopen.",
                    p,
                ));
        }
        body.push(switch(
            "Closing the window keeps Arcane Uplink running in the tray",
            self.close_to_tray && confirmed,
            confirmed.then_some(Message::CloseToTray),
            p,
        ))
        .push(hint(
            "When this is off, closing the window quits Arcane Uplink and closes your widgets.",
            p,
        ))
        .into()
    }

    /// The missing-extension notice, the install button and the result of the last attempt.
    fn install_controls<'a>(&'a self, p: crate::theme::Palette) -> Element<'a, Message> {
        let label = if self.installing {
            "Installing..."
        } else {
            "Install tray extension"
        };
        let mut controls = column![
            Badge::new("Tray extension not found")
                .tone(Tone::Warning)
                .view(p),
            hint(
                "GNOME needs the \"AppIndicator and KStatusNotifierItem Support\" extension to \
                 show the tray icon. GNOME Shell asks you to confirm before it installs it.",
                p,
            ),
            row![action(
                label,
                (!self.installing).then_some(Message::InstallExtension),
                ButtonKind::Primary,
                p,
            )],
        ]
        .spacing(8);
        controls = match &self.install_result {
            Some(InstallOutcome::Installed) => controls.push(
                Badge::new("Tray extension installed")
                    .tone(Tone::Success)
                    .view(p),
            ),
            Some(InstallOutcome::Cancelled) => {
                controls.push(hint("Installation cancelled. Nothing was changed.", p))
            }
            Some(InstallOutcome::NeedsRelogin) => controls.push(hint(
                "Log out and back in to finish installing the tray extension.",
                p,
            )),
            Some(InstallOutcome::Blocked(_)) => controls.push(error_line(
                "GNOME does not allow installing extensions on this system. Ask your \
                 administrator, or install your distribution's AppIndicator extension package.",
                p,
            )),
            Some(InstallOutcome::Failed(_)) => controls.push(error_line(
                "Could not install the tray extension. Check your internet connection and try \
                 again.",
                p,
            )),
            None => controls,
        };
        controls.into()
    }
}

/// Puts every UI preference back to its default and applies it live.
pub fn reset_ui_config(ctx: &mut AppCtx) {
    ctx.update_config(|c| {
        // The desktop still starts the app after a reset, so the record of it stays.
        let autostart = c.ui_state_bool(keys::STARTUP_PORTAL_AUTOSTART, false);
        *c = UiConfig::default();
        c.set_ui_state_bool(keys::STARTUP_PORTAL_AUTOSTART, autostart, false);
    });
    let _ = crate::format::time::TimeZoneSetting::apply(None);
    crate::format::time::ClockStyle::apply(crate::format::time::ClockStyle::default());
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Copies `path` to `<path>.<stamp>.bak` and returns the copy, or `None` when there is no file.
pub fn backup_file(path: &Path, stamp: u64) -> std::io::Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{stamp}.bak"));
    let target = PathBuf::from(name);
    std::fs::copy(path, &target)?;
    Ok(Some(target))
}

#[cfg(test)]
impl State {
    /// Opens a dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self) -> Message {
        self.confirm_clear = true;
        Message::CancelClear
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::Mutex;

    use iced::futures::StreamExt;
    use iced_runtime::{task::into_stream, Action};

    use super::*;
    use crate::features::settings::testing::ctx;

    #[derive(Clone)]
    struct Entries(Arc<Mutex<LoginEntries>>);

    impl Entries {
        fn get(&self) -> LoginEntries {
            *self.0.lock().unwrap()
        }

        fn set(&self, entries: LoginEntries) {
            *self.0.lock().unwrap() = entries;
        }
    }

    /// Runs `task` to its end, feeding what it yields back into `state`.
    fn drive(state: &mut State, ctx: &mut AppCtx, task: Task<Message>) {
        let Some(stream) = into_stream(task) else {
            return;
        };
        let actions = ctx.runtime.clone().block_on(stream.collect::<Vec<_>>());
        for action in actions {
            if let Action::Output(message) = action {
                send(state, ctx, message);
            }
        }
    }

    fn send(state: &mut State, ctx: &mut AppCtx, message: Message) {
        let task = state.update(message, ctx);
        drive(state, ctx, task);
    }

    fn start(state: &mut State, ctx: &mut AppCtx, run_elevated: bool) {
        let task = state.start(run_elevated);
        drive(state, ctx, task);
    }

    /// Changing the task panics unless the process is elevated, the way Task Scheduler refuses.
    struct FakeLogin {
        entries: Entries,
        fail: bool,
        elevated: bool,
    }

    impl LoginItem for FakeLogin {
        fn entries(&self) -> Result<LoginEntries, String> {
            Ok(self.entries.get())
        }

        fn set_run_entry(&self, enabled: bool) -> Result<(), String> {
            if self.fail {
                return Err("denied".into());
            }
            let mut entries = self.entries.get();
            entries.run_entry = enabled;
            self.entries.set(entries);
            Ok(())
        }

        fn set_task(&self, enabled: bool) -> Result<(), String> {
            assert!(self.elevated, "the task changed without elevation");
            if self.fail {
                return Err("denied".into());
            }
            let mut entries = self.entries.get();
            entries.task = enabled;
            self.entries.set(entries);
            Ok(())
        }
    }

    fn state(ctx: &AppCtx, fail: bool) -> (State, Entries) {
        state_as(ctx, fail, AdminAccess::Administrator)
    }

    fn state_as(ctx: &AppCtx, fail: bool, admin: AdminAccess) -> (State, Entries) {
        state_with(ctx, fail, admin, LoginEntries::default())
    }

    fn state_with(
        ctx: &AppCtx,
        fail: bool,
        admin: AdminAccess,
        initial: LoginEntries,
    ) -> (State, Entries) {
        let entries = Entries(Arc::new(Mutex::new(initial)));
        let login = FakeLogin {
            entries: entries.clone(),
            fail,
            elevated: admin == AdminAccess::Elevated,
        };
        let mut state = State::with_login(Ok(Arc::new(login)), admin, ctx);
        let read = ctx.runtime.block_on(async {
            into_stream(state.refresh(ctx))
                .expect("a read")
                .collect::<Vec<_>>()
                .await
        });
        for action in read {
            if let Action::Output(Message::EntriesRead(_, entries)) = action {
                state.show_entries(entries);
            }
        }
        (state, entries)
    }

    fn entries(run_entry: bool, task: bool) -> LoginEntries {
        LoginEntries { run_entry, task }
    }

    #[test]
    fn an_elevated_instance_swaps_the_login_entry_for_the_task_and_back() {
        let (_rt, mut ctx) = ctx();
        let (mut state, live) =
            state_with(&ctx, false, AdminAccess::Elevated, entries(true, false));
        assert_eq!(state.autostart, Some(true));

        send(&mut state, &mut ctx, Message::RunElevated(true));
        assert_eq!(live.get(), entries(false, true));
        assert_eq!(state.autostart, Some(true));

        send(&mut state, &mut ctx, Message::RunElevated(false));
        assert_eq!(live.get(), entries(true, false));

        send(&mut state, &mut ctx, Message::RunElevated(true));
        send(&mut state, &mut ctx, Message::Autostart(false));
        assert_eq!(live.get(), entries(false, false));
        assert_eq!(state.autostart, Some(false));

        send(&mut state, &mut ctx, Message::Autostart(true));
        assert_eq!(live.get(), entries(false, true));
        assert_eq!(ctx.toasts.options().count(), 0);
    }

    #[test]
    fn an_unelevated_administrator_keeps_the_login_entry_and_is_offered_elevation() {
        let (_rt, mut ctx) = ctx();
        ctx.can_request_elevation = true;
        let (mut state, live) = state_with(
            &ctx,
            false,
            AdminAccess::Administrator,
            entries(true, false),
        );
        send(&mut state, &mut ctx, Message::RunElevated(true));
        assert_eq!(live.get(), entries(true, false));
        assert_eq!(state.pending_task(true), Some(PendingTask::Create));
        let toasts: Vec<_> = ctx.toasts.options().cloned().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(SIGN_IN_ELEVATED));
        assert_eq!(toasts[0].message, CREATE_WAITS);
        assert_eq!(
            toasts[0].action.as_ref().map(|a| a.kind),
            Some(ToastActionKind::RunAsAdministrator)
        );
    }

    #[test]
    fn enabling_without_elevation_uses_the_login_entry_until_the_task_exists() {
        let (_rt, mut ctx) = ctx();
        ctx.update_config(|c| c.run_elevated = true);
        let (mut state, live) = state(&ctx, false);
        send(&mut state, &mut ctx, Message::Autostart(true));
        assert_eq!(live.get(), entries(true, false));
        assert_eq!(state.autostart, Some(true));
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert!(toasts[0].action.is_none(), "this process cannot elevate");
    }

    #[test]
    fn turning_off_without_elevation_keeps_the_task_and_says_why() {
        let (_rt, mut ctx) = ctx();
        ctx.update_config(|c| c.run_elevated = true);
        let (mut state, live) = state_with(
            &ctx,
            false,
            AdminAccess::Administrator,
            entries(false, true),
        );
        send(&mut state, &mut ctx, Message::Autostart(false));
        assert_eq!(live.get(), entries(false, true));
        assert_eq!(state.autostart, Some(true));
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(AUTOSTART_FAILED));
        assert_eq!(toasts[0].message, TURN_OFF_NEEDS_ADMIN);
    }

    #[test]
    fn an_elevated_start_completes_the_change_an_unelevated_instance_left() {
        let (_rt, mut ctx) = ctx();
        let (mut state, live) =
            state_with(&ctx, false, AdminAccess::Elevated, entries(true, false));
        start(&mut state, &mut ctx, true);
        assert_eq!(live.get(), entries(false, true));

        let (mut off, live) = state_with(&ctx, false, AdminAccess::Elevated, entries(false, true));
        start(&mut off, &mut ctx, false);
        assert_eq!(live.get(), entries(true, false));

        let (mut idle, live) =
            state_with(&ctx, false, AdminAccess::Elevated, entries(false, false));
        start(&mut idle, &mut ctx, true);
        assert_eq!(
            live.get(),
            entries(false, false),
            "launch at sign-in stays off"
        );
    }

    #[test]
    fn a_failed_task_change_keeps_the_login_entry() {
        let (_rt, mut ctx) = ctx();
        ctx.update_config(|c| c.run_elevated = true);
        let (mut state, live) = state_with(&ctx, true, AdminAccess::Elevated, entries(true, false));
        send(&mut state, &mut ctx, Message::Autostart(true));
        assert_eq!(live.get(), entries(true, false));
        assert_eq!(state.autostart, Some(true));
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts[0].title.as_deref(), Some(AUTOSTART_FAILED));
    }

    #[test]
    fn resetting_preferences_retires_the_sign_in_task() {
        let (_rt, mut ctx) = ctx();
        ctx.update_config(|c| c.run_elevated = true);
        let (mut state, live) =
            state_with(&ctx, false, AdminAccess::Elevated, entries(false, true));
        reset_ui_config(&mut ctx);
        let task = state.sync_login(None, false, false);
        drive(&mut state, &mut ctx, task);
        assert_eq!(live.get(), entries(true, false));
    }

    #[test]
    fn run_elevated_is_offered_only_to_a_windows_administrator() {
        let (_rt, ctx) = ctx();
        for (admin, offered) in [
            (AdminAccess::Unsupported, false),
            (AdminAccess::Standard, false),
            (AdminAccess::Administrator, true),
            (AdminAccess::Elevated, true),
        ] {
            let (state, _) = state_as(&ctx, false, admin);
            assert_eq!(state.offers_run_elevated(), offered, "{admin:?}");
        }
    }

    #[test]
    fn run_elevated_writes_its_field_only_where_offered() {
        let (_rt, mut ctx) = ctx();
        for admin in [AdminAccess::Unsupported, AdminAccess::Standard] {
            let (mut hidden, _) = state_as(&ctx, false, admin);
            send(&mut hidden, &mut ctx, Message::RunElevated(true));
            assert!(!ctx.ui.run_elevated, "{admin:?}");
        }
        let (mut state, _) = state(&ctx, false);
        send(&mut state, &mut ctx, Message::RunElevated(true));
        assert!(ctx.ui.run_elevated);
        send(&mut state, &mut ctx, Message::RunElevated(false));
        assert!(!ctx.ui.run_elevated);
    }

    #[test]
    fn show_window_at_sign_in_is_saved_only_while_sign_in_start_is_on() {
        let (_rt, mut ctx) = ctx();
        let (mut state, _) = state(&ctx, false);
        send(&mut state, &mut ctx, Message::ShowWindowAtSignIn(true));
        assert!(!state.starts_at_sign_in());
        assert!(!ctx.ui.show_window_at_sign_in);

        send(&mut state, &mut ctx, Message::Autostart(true));
        assert!(state.starts_at_sign_in());
        send(&mut state, &mut ctx, Message::ShowWindowAtSignIn(true));
        assert!(ctx.ui.show_window_at_sign_in);
        send(&mut state, &mut ctx, Message::ShowWindowAtSignIn(false));
        assert!(!ctx.ui.show_window_at_sign_in);
    }

    /// Answers a read only when the test lets it, the way a hanging `schtasks` would not.
    struct SlowLogin(Mutex<Receiver<()>>);

    impl LoginItem for SlowLogin {
        fn entries(&self) -> Result<LoginEntries, String> {
            let gate = self.0.lock().unwrap();
            let _ = gate.recv_timeout(std::time::Duration::from_secs(5));
            Ok(LoginEntries::default())
        }

        fn set_run_entry(&self, _enabled: bool) -> Result<(), String> {
            Ok(())
        }

        fn set_task(&self, _enabled: bool) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn a_slow_sign_in_command_does_not_hold_up_an_update() {
        let (_rt, mut ctx) = ctx();
        let (release, gate) = channel();
        let login = Arc::new(SlowLogin(Mutex::new(gate)));
        let mut state = State::with_login(Ok(login), AdminAccess::Administrator, &ctx);

        let started = std::time::Instant::now();
        let read = state.refresh(&ctx);
        let change = state.update(Message::Autostart(true), &mut ctx);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(state.autostart_pending && state.blocks_restart());
        assert!(state.update(Message::Autostart(false), &mut ctx).units() == 0);

        drop(release);
        drive(&mut state, &mut ctx, change);
        assert!(!state.autostart_pending);
        assert_eq!(state.autostart, Some(true));
        drive(&mut state, &mut ctx, read);
        assert_eq!(
            state.autostart,
            Some(true),
            "a read begun before the change is dropped"
        );
    }

    #[test]
    fn click_target_writes_its_field() {
        let (_rt, mut ctx) = ctx();
        let (mut state, _) = state(&ctx, false);
        for target in [
            ClickTarget::Alerts,
            ClickTarget::LastView,
            ClickTarget::Overview,
            ClickTarget::Events,
        ] {
            send(&mut state, &mut ctx, Message::ClickTarget(target));
            assert_eq!(ctx.ui.click_target, target);
        }
    }

    #[test]
    fn tray_confirmation_writes_its_field() {
        let (_rt, mut ctx) = ctx();
        let (mut state, _) = state(&ctx, false);
        state.tray_host = TrayHostState::GnomeWithHost;
        send(&mut state, &mut ctx, Message::TrayVisibleConfirmed(true));
        assert!(ctx.ui.tray_visible_confirmed);
    }

    fn flatpak_state(ctx: &AppCtx) -> State {
        let mut state = State::for_flatpak(AdminAccess::Unsupported, ctx);
        state.dev_build = false;
        state
    }

    #[test]
    fn a_flatpak_waits_for_the_desktop_and_shows_what_it_answered() {
        let (_rt, mut ctx) = ctx();
        let mut state = flatpak_state(&ctx);
        start(&mut state, &mut ctx, false);
        assert_eq!(state.autostart, Some(false));

        let _ = state.update(Message::Autostart(true), &mut ctx);
        assert!(state.autostart_pending && state.blocks_restart());
        assert_eq!(state.autostart, Some(false), "not on before the answer");

        send(
            &mut state,
            &mut ctx,
            Message::AutostartAnswered(true, Ok(true)),
        );
        assert!(!state.autostart_pending);
        assert_eq!(state.autostart, Some(true));
        assert_eq!(ctx.toasts.options().count(), 0);
        assert_eq!(flatpak_state(&ctx).autostart, Some(true), "remembered");

        reset_ui_config(&mut ctx);
        let task = state.sync_login(None, false, false);
        drive(&mut state, &mut ctx, task);
        let _ = state.refresh(&ctx);
        assert_eq!(state.autostart, Some(true), "kept through a reset");
    }

    #[test]
    fn a_flatpak_says_why_it_cannot_start_at_sign_in() {
        for (answer, message) in [
            (Ok(false), PORTAL_DENIED),
            (Err(PortalError::Denied), PORTAL_DENIED),
            (Err(PortalError::NoPortal), PORTAL_MISSING),
            (Err(PortalError::Timeout), PORTAL_SILENT),
        ] {
            let (_rt, mut ctx) = ctx();
            let mut state = flatpak_state(&ctx);
            send(
                &mut state,
                &mut ctx,
                Message::AutostartAnswered(true, answer),
            );
            assert_eq!(state.autostart, Some(false));
            let messages: Vec<_> = ctx.toasts.options().map(|t| t.message.clone()).collect();
            assert_eq!(messages, [message]);
        }
    }

    #[test]
    fn a_flatpak_never_offers_to_install_the_tray_extension() {
        let (_rt, mut ctx) = ctx();
        let mut state = flatpak_state(&ctx);
        state.tray_created = true;
        state.tray_host = TrayHostState::GnomeMissing;
        assert!(!state.offers_install() && state.asks_manual_install());
        send(&mut state, &mut ctx, Message::InstallExtension);
        assert!(!state.installing);
    }

    #[test]
    fn autostart_toggles_the_login_item() {
        let (_rt, mut ctx) = ctx();
        let (mut state, flag) = state(&ctx, false);
        assert_eq!(state.autostart, Some(false));
        send(&mut state, &mut ctx, Message::Autostart(true));
        assert_eq!(flag.get(), entries(true, false));
        assert_eq!(state.autostart, Some(true));
    }

    #[test]
    fn a_development_build_never_starts_at_sign_in_and_says_why() {
        let (_rt, mut ctx) = ctx();
        ctx.update_config(|c| c.run_elevated = true);
        let mut state = State::for_dev_build(AdminAccess::Elevated, &ctx);
        start(&mut state, &mut ctx, true);
        assert_eq!(state.entries, Some(entries(false, false)));
        assert_eq!(ctx.toasts.options().count(), 0);

        send(&mut state, &mut ctx, Message::Autostart(true));
        assert_eq!(state.autostart, Some(false));
        let messages: Vec<_> = ctx.toasts.options().map(|t| t.message.clone()).collect();
        assert_eq!(messages, [DEV_BUILD_SIGN_IN]);
    }

    #[test]
    fn a_failed_autostart_change_toasts_the_error_and_keeps_the_state() {
        let (_rt, mut ctx) = ctx();
        let (mut state, flag) = state(&ctx, true);
        send(&mut state, &mut ctx, Message::Autostart(true));
        assert!(!flag.get().enabled());
        assert_eq!(state.autostart, Some(false));
        assert_eq!(state.autostart_error, None);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(AUTOSTART_FAILED));
        assert_eq!(toasts[0].message, AUTOSTART_UPDATE_FAILED);
        assert!(toasts[0].action.is_none());
    }

    /// A context whose close-to-tray choice is stored in a scratch directory.
    fn tray_ctx(name: &str) -> (tokio::runtime::Runtime, AppCtx, PathBuf) {
        let (rt, mut ctx) = ctx();
        let dir = std::env::temp_dir().join(format!("uplink-tray-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ctx.tray_settings = Some(std::sync::Arc::new(
            uplink_host::tray_settings::TraySettingsStore::in_dir(&dir),
        ));
        (rt, ctx, dir)
    }

    #[test]
    fn close_to_tray_needs_a_tray() {
        let (_rt, mut ctx, dir) = tray_ctx("no-tray");
        let (mut state, _) = state(&ctx, false);
        assert_eq!(state.tray_host, TrayHostState::NotGnome);
        send(&mut state, &mut ctx, Message::CloseToTray(true));
        assert!(!state.close_to_tray);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn close_to_tray_needs_no_confirmation_off_gnome() {
        let (_rt, mut ctx, dir) = tray_ctx("off-gnome");
        let (mut state, _) = state(&ctx, false);
        state.tray_created = true;
        assert!(!ctx.ui.tray_visible_confirmed);
        send(&mut state, &mut ctx, Message::CloseToTray(true));
        assert!(state.close_to_tray);
        assert!(!state.asks_confirmation());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn close_to_tray_on_gnome_needs_the_confirmed_icon() {
        let (_rt, mut ctx, dir) = tray_ctx("gnome");
        let (mut state, _) = state(&ctx, false);
        state.tray_created = true;
        state.tray_host = TrayHostState::GnomeWithHost;
        assert!(state.asks_confirmation());
        send(&mut state, &mut ctx, Message::CloseToTray(true));
        assert!(!state.close_to_tray, "an unconfirmed icon vetoes it");

        send(&mut state, &mut ctx, Message::TrayVisibleConfirmed(true));
        send(&mut state, &mut ctx, Message::CloseToTray(true));
        assert!(state.close_to_tray);

        send(&mut state, &mut ctx, Message::TrayVisibleConfirmed(false));
        assert!(
            !state.close_to_tray,
            "withdrawing the confirmation turns it off"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_install_button_shows_only_on_gnome_without_the_extension() {
        let (_rt, ctx) = ctx();
        let (mut state, _) = state(&ctx, false);
        state.tray_created = true;
        for (host, offered) in [
            (TrayHostState::NotGnome, false),
            (TrayHostState::GnomeWithHost, false),
            (TrayHostState::GnomeMissing, true),
            (TrayHostState::GnomeInstalledDisabled, true),
        ] {
            state.tray_host = host;
            assert_eq!(state.offers_install(), offered, "{host:?}");
        }
        state.tray_host = TrayHostState::GnomeMissing;
        state.tray_created = false;
        assert!(!state.offers_install(), "no tray, nothing to install for");
        assert!(!state.asks_confirmation());
    }

    #[test]
    fn installing_the_extension_runs_once_and_records_the_outcome() {
        let (_rt, mut ctx) = ctx();
        let (mut state, _) = state(&ctx, false);
        state.tray_created = true;

        send(&mut state, &mut ctx, Message::InstallExtension);
        assert!(!state.installing, "not offered off GNOME");

        state.tray_host = TrayHostState::GnomeMissing;
        let _ = state.update(Message::InstallExtension, &mut ctx);
        assert!(state.installing);

        let _ = state.update(
            Message::ExtensionInstalled(InstallOutcome::Cancelled),
            &mut ctx,
        );
        assert!(!state.installing);
        assert_eq!(state.install_result, Some(InstallOutcome::Cancelled));
        assert_eq!(state.tray_host, TrayHostState::GnomeMissing);

        send(
            &mut state,
            &mut ctx,
            Message::HostDetected(TrayHostState::GnomeWithHost),
        );
        assert!(!state.offers_install());
    }

    #[test]
    fn resetting_restores_every_default() {
        let (_rt, mut ctx) = ctx();
        ctx.update_config(|c| {
            c.theme_id = "midnight".into();
            c.click_target = ClickTarget::Alerts;
            c.home_location = Some(crate::config::HomeLocation { lat: 1.0, lon: 2.0 });
        });
        reset_ui_config(&mut ctx);
        assert_eq!(ctx.ui, UiConfig::default());
    }

    #[test]
    fn backup_copies_the_file_aside_and_skips_a_missing_one() {
        let dir =
            std::env::temp_dir().join(format!("uplink-settings-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ui.json");
        assert_eq!(backup_file(&file, 7).unwrap(), None);
        std::fs::write(&file, b"{}").unwrap();
        let copy = backup_file(&file, 7).unwrap().unwrap();
        assert_eq!(copy, dir.join("ui.json.7.bak"));
        assert_eq!(std::fs::read(copy).unwrap(), b"{}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
