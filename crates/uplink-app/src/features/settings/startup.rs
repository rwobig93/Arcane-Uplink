//! OS tab: launch at login, running as administrator, close to tray, the tray and notification
//! click target, and resetting saved preferences.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use iced::widget::{column, row, text};
use iced::{Alignment, Element};

use super::form::{action, choices, error_line, hint, panel, scroll_page, setting_row, switch};
use crate::config::{ClickTarget, ConfigStore, UiConfig};
use crate::kit::badge::{Badge, Tone};
use crate::kit::modal::Modal;
use crate::kit::toast::ToastOptions;
use crate::platform::autostart::Autostart;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::startup::AdminAccess;
use crate::theme::ButtonKind;

const AUTOSTART_FAILED: &str = "Could not change launch at sign-in";

#[derive(Debug, Clone)]
pub enum Message {
    Autostart(bool),
    RunElevated(bool),
    TrayVisibleConfirmed(bool),
    CloseToTray(bool),
    ClickTarget(ClickTarget),
    AskClear,
    CancelClear,
    ConfirmClear,
}

/// The operating system's launch-at-login entry.
pub trait LoginItem {
    fn is_enabled(&self) -> Result<bool, String>;
    fn set_enabled(&self, enabled: bool) -> Result<(), String>;
}

impl LoginItem for Autostart {
    fn is_enabled(&self) -> Result<bool, String> {
        Autostart::is_enabled(self).map_err(|e| e.to_string())
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        Autostart::set_enabled(self, enabled).map_err(|e| e.to_string())
    }
}

pub struct State {
    login: Result<Box<dyn LoginItem>, String>,
    admin: AdminAccess,
    autostart: Option<bool>,
    autostart_error: Option<String>,
    tray_created: bool,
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
    pub fn new(ctx: &AppCtx) -> Self {
        let login = Autostart::new()
            .map(|a| Box::new(a) as Box<dyn LoginItem>)
            .map_err(|e| e.to_string());
        Self::with_login(login, AdminAccess::current(), ctx)
    }

    fn with_login(
        login: Result<Box<dyn LoginItem>, String>,
        admin: AdminAccess,
        ctx: &AppCtx,
    ) -> Self {
        let mut state = Self {
            login,
            admin,
            autostart: None,
            autostart_error: None,
            tray_created: false,
            close_to_tray: false,
            confirm_clear: false,
            clear_result: None,
        };
        state.refresh(ctx);
        state
    }

    /// Re-reads what lives outside the UI config: the login entry and the tray.
    pub fn refresh(&mut self, ctx: &AppCtx) {
        self.tray_created = ctx.tray.created();
        self.close_to_tray = ctx
            .tray_settings
            .as_ref()
            .is_some_and(|store| store.requested());
        match &self.login {
            Ok(login) => match login.is_enabled() {
                Ok(enabled) => {
                    self.autostart = Some(enabled);
                    self.autostart_error = None;
                }
                Err(error) => self.autostart_error = Some(error),
            },
            Err(error) => self.autostart_error = Some(error.clone()),
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) {
        match message {
            Message::Autostart(enabled) => {
                self.autostart_error = None;
                let result = match &self.login {
                    Ok(login) => login.set_enabled(enabled),
                    Err(error) => Err(error.clone()),
                };
                match result {
                    Ok(()) => self.autostart = Some(enabled),
                    Err(error) => {
                        ctx.toast(ToastOptions::error(error).title(AUTOSTART_FAILED));
                    }
                }
            }
            Message::RunElevated(enabled) => {
                if self.offers_run_elevated() {
                    ctx.update_config(|c| c.run_elevated = enabled);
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
                if ctx.ui.tray_visible_confirmed && self.tray_created {
                    self.set_close_to_tray(enabled, ctx);
                }
            }
            Message::ClickTarget(target) => ctx.update_config(|c| c.click_target = target),
            Message::AskClear => {
                self.clear_result = None;
                self.confirm_clear = true;
            }
            Message::CancelClear => self.confirm_clear = false,
            Message::ConfirmClear => {
                self.confirm_clear = false;
                self.clear_result = Some(self.clear_preferences(ctx));
            }
        }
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
        Ok(backup)
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let mut login = column![switch(
            "Start Arcane Uplink when I sign in",
            self.autostart.unwrap_or(false),
            self.autostart.is_some().then_some(Message::Autostart),
            p,
        )]
        .spacing(6);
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
        let page = scroll_page(
            panels
                .push(panel("Tray icon", self.tray_body(ctx, p), p))
                .push(panel(
                    "When I click the tray icon or a notification",
                    click,
                    p,
                ))
                .push(panel("Reset preferences", clear, p)),
            p,
        );

        if !self.confirm_clear {
            return page;
        }
        let footer = row![
            action("Cancel", Some(Message::CancelClear), ButtonKind::Ghost, p),
            action(
                "Reset preferences",
                Some(Message::ConfirmClear),
                ButtonKind::Danger,
                p
            ),
        ]
        .spacing(8);
        Modal::new(
            page,
            column![
                text(
                    "This resets your theme, window and display options, home location and tray \
                     choice to their defaults. A backup copy of your current preferences is \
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
        .view(p)
    }

    fn admin_body<'a>(&'a self, ctx: &ViewCtx, p: crate::theme::Palette) -> Element<'a, Message> {
        let on = ctx.config.run_elevated;
        let mut body = column![
            switch(
                "Always run as administrator",
                on,
                Some(Message::RunElevated),
                p,
            ),
            hint(
                "Arcane Uplink asks Windows for administrator rights each time it starts, so \
                 changes that need them work without a \"Run as administrator\" prompt. \
                 Everything the app does, such as file dialogs and exports, then also runs as \
                 administrator.",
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
        let confirmed = ctx.config.tray_visible_confirmed;
        column![
            switch(
                "I can see the tray icon",
                confirmed,
                Some(Message::TrayVisibleConfirmed),
                p,
            ),
            hint(
                "Confirm this before turning on the setting below. If you cannot see the \
                 icon you may not be able to reopen the window. On GNOME the tray icon needs \
                 the \"AppIndicator and KStatusNotifierItem Support\" extension; without it, \
                 keep the setting below off.",
                p,
            ),
            switch(
                "Closing the window keeps Arcane Uplink running in the tray",
                self.close_to_tray && confirmed,
                confirmed.then_some(Message::CloseToTray),
                p,
            ),
            hint(
                "When this is off, closing the window quits Arcane Uplink and closes your widgets.",
                p,
            ),
        ]
        .spacing(10)
        .align_x(Alignment::Start)
        .into()
    }
}

/// Puts every UI preference back to its default and applies it live.
pub fn reset_ui_config(ctx: &mut AppCtx) {
    ctx.update_config(|c| *c = UiConfig::default());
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
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::features::settings::testing::ctx;

    struct FakeLogin {
        enabled: Rc<Cell<bool>>,
        fail: bool,
    }

    impl LoginItem for FakeLogin {
        fn is_enabled(&self) -> Result<bool, String> {
            Ok(self.enabled.get())
        }

        fn set_enabled(&self, enabled: bool) -> Result<(), String> {
            if self.fail {
                return Err("denied".into());
            }
            self.enabled.set(enabled);
            Ok(())
        }
    }

    fn state(ctx: &AppCtx, fail: bool) -> (State, Rc<Cell<bool>>) {
        state_as(ctx, fail, AdminAccess::Administrator)
    }

    fn state_as(ctx: &AppCtx, fail: bool, admin: AdminAccess) -> (State, Rc<Cell<bool>>) {
        let flag = Rc::new(Cell::new(false));
        let login = FakeLogin {
            enabled: flag.clone(),
            fail,
        };
        (State::with_login(Ok(Box::new(login)), admin, ctx), flag)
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
            hidden.update(Message::RunElevated(true), &mut ctx);
            assert!(!ctx.ui.run_elevated, "{admin:?}");
        }
        let (mut state, _) = state(&ctx, false);
        state.update(Message::RunElevated(true), &mut ctx);
        assert!(ctx.ui.run_elevated);
        state.update(Message::RunElevated(false), &mut ctx);
        assert!(!ctx.ui.run_elevated);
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
            state.update(Message::ClickTarget(target), &mut ctx);
            assert_eq!(ctx.ui.click_target, target);
        }
    }

    #[test]
    fn tray_confirmation_writes_its_field() {
        let (_rt, mut ctx) = ctx();
        let (mut state, _) = state(&ctx, false);
        state.update(Message::TrayVisibleConfirmed(true), &mut ctx);
        assert!(ctx.ui.tray_visible_confirmed);
    }

    #[test]
    fn autostart_toggles_the_login_item() {
        let (_rt, mut ctx) = ctx();
        let (mut state, flag) = state(&ctx, false);
        assert_eq!(state.autostart, Some(false));
        state.update(Message::Autostart(true), &mut ctx);
        assert!(flag.get());
        assert_eq!(state.autostart, Some(true));
    }

    #[test]
    fn a_failed_autostart_change_toasts_the_error_and_keeps_the_state() {
        let (_rt, mut ctx) = ctx();
        let (mut state, flag) = state(&ctx, true);
        state.update(Message::Autostart(true), &mut ctx);
        assert!(!flag.get());
        assert_eq!(state.autostart, Some(false));
        assert_eq!(state.autostart_error, None);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(AUTOSTART_FAILED));
        assert_eq!(toasts[0].message, "denied");
        assert!(toasts[0].action.is_none());
    }

    #[test]
    fn close_to_tray_needs_a_tray_and_a_confirmed_icon() {
        let (_rt, mut ctx) = ctx();
        ctx.tray_settings = None;
        let (mut state, _) = state(&ctx, false);
        state.update(Message::CloseToTray(true), &mut ctx);
        assert!(!state.close_to_tray);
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
