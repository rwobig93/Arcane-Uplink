//! Settings > Updates: version and check status, install, and the automatic-update form.

use iced::widget::{column, row, space, text, text_input};
use iced::{Alignment, Element, Length};
use uplink_proto::updates::InstallOutcome;

use super::validation::{validate_interval_input, validate_time_input};
use super::{FooterState, Message, State};
use crate::kit::badge::{Badge, Tone};
use crate::kit::form::action_button;
use crate::kit::last_updated::format_absolute;
use crate::kit::panel::Panel;
use crate::kit::toggle::toggle;
use crate::shell::ctx::ViewCtx;
use crate::theme::ButtonKind;

const SERVICE_ONLY: &str = "Updates installed here are for the Arcane Uplink service only. The \
                            Flatpak app updates separately, from the release page.";

pub fn section<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    if let Some(reason) = state
        .unavailable
        .as_ref()
        .filter(|_| state.status.is_none())
    {
        let mut body = column![text(unavailable_text(reason))
            .size(13)
            .color(p.text_secondary)]
        .spacing(12);
        if let Some(restart) = restart_setting(state, ctx) {
            body = body.push(restart);
        }
        return Panel::new(body).title("Updates").view(p);
    }

    let current = state.status.as_ref().map_or("-", |s| s.current.as_str());
    let checked = state
        .status
        .as_ref()
        .and_then(|s| s.checked_at_unix_ms)
        .and_then(|ms| u64::try_from(ms).ok())
        .map_or_else(|| "-".to_owned(), format_absolute);

    let check = action_button(
        p,
        if state.check_pending {
            "Checking..."
        } else {
            "Check now"
        },
        ButtonKind::Ghost,
        (!state.check_pending).then_some(Message::CheckNow),
    );

    let mut versions = column![text(version_text(current, state.sandboxed)).size(13)].spacing(8);
    if state.sandboxed {
        versions =
            versions.push(text(format!("App version: {}", env!("CARGO_PKG_VERSION"))).size(13));
    }
    if let Some(notice) = state.app_notice() {
        versions = versions.push(text(notice).size(13).color(p.text_secondary));
        // A newer release below already has this button.
        let offered = state
            .status
            .as_ref()
            .and_then(|s| s.latest.as_ref())
            .is_some_and(|l| l.update_available && !l.release_page_url.is_empty());
        if !offered {
            versions = versions.push(action_button(
                p,
                "Open release page",
                ButtonKind::Ghost,
                Some(Message::OpenReleasePage(state.release_page())),
            ));
        }
    }
    let mut body = column![
        versions,
        row![
            text(format!("Last checked: {checked}"))
                .size(13)
                .width(Length::Fill),
            check
        ]
        .align_y(Alignment::Center)
        .spacing(10),
    ]
    .spacing(8);

    if let Some(last) = state.status.as_ref().and_then(|s| s.last_install.as_ref()) {
        body = body.push(text(last_install_text(last, state.sandboxed)).size(13));
    }

    if let Some(error) = state.status.as_ref().and_then(|s| s.error.as_ref()) {
        body = body.push(
            text(format!(
                "{} Try again later.",
                super::footer::plain_check_error(error)
            ))
            .size(12)
            .color(p.danger),
        );
    }
    if let Some(error) = &state.check_error {
        body = body.push(failure_line(error, p));
    }
    body = body.push(release_block(state, ctx));
    if matches!(state.footer_state(), FooterState::Overdue { .. }) {
        body = body.push(
            column![
                text(super::footer::OVERDUE_ADVICE).size(12).color(p.text),
                state.status_command.view(p).map(Message::StatusCommand),
            ]
            .spacing(8),
        );
    }
    body = body.push(form(state, ctx));
    if let Some(restart) = restart_setting(state, ctx) {
        body = body.push(restart);
    }
    Panel::new(body).title("Updates").view(p)
}

/// The version the service reports, which in a Flatpak is not the app's.
fn version_text(current: &str, service_only: bool) -> String {
    let what = if service_only { "Service" } else { "Current" };
    format!("{what} version: {current}")
}

/// How the last update made by the service ended.
fn last_install_text(last: &InstallOutcome, service_only: bool) -> String {
    let update = if service_only {
        "Last service update"
    } else {
        "Last update"
    };
    let when =
        u64::try_from(last.finished_at_unix_ms).map_or_else(|_| "-".to_owned(), format_absolute);
    if last.succeeded {
        format!(
            "{update}: {} to {}, {when}",
            last.from_version, last.version
        )
    } else {
        format!("{update}: {} was not installed, {when}", last.version)
    }
}

fn unavailable_text(reason: &str) -> String {
    format!("Update settings are unavailable. {reason}")
}

/// Whether the app can find a new version of itself to restart into. Elsewhere than Linux the
/// installer closes and reopens the app, and in a Flatpak a restart opens the same version.
fn offers_restart(linux: bool, sandboxed: bool) -> bool {
    linux && !sandboxed
}

/// The app's own restart switch, which works without the service.
fn restart_setting<'a>(state: &State, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
    let p = ctx.palette;
    offers_restart(cfg!(target_os = "linux"), state.sandboxed).then(|| {
        column![
            toggle(p, ctx.config.restart_after_update)
                .label("Restart the app after an update")
                .size(18)
                .text_size(13)
                .on_toggle(Message::SetRestartAfterUpdate),
            text(
                "Opens the new version once it is installed, after any open dialog or unsaved \
                 change is finished. On by default."
            )
            .size(12)
            .color(p.text_secondary),
        ]
        .spacing(4)
        .into()
    })
}

fn install_label(failed: bool, service_only: bool) -> &'static str {
    match (failed, service_only) {
        (false, false) => "Install update",
        (true, false) => "Retry install",
        (false, true) => "Install service update",
        (true, true) => "Retry service install",
    }
}

/// The newer release, with its notes and the install or release-page action.
fn release_block<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let Some(status) = state.status.as_ref() else {
        return space().into();
    };
    let Some(latest) = status.latest.as_ref().filter(|l| l.update_available) else {
        return space().into();
    };
    let mut block = column![row![
        text(format!("Version {} is available", latest.version))
            .size(13)
            .color(p.text),
        Badge::new("New").tone(Tone::Info).view(p),
    ]
    .spacing(8)
    .align_y(Alignment::Center)]
    .spacing(6);
    if !latest.notes.trim().is_empty() {
        block = block.push(
            text(latest.notes.trim().to_owned())
                .size(12)
                .color(p.text_secondary),
        );
    }

    let footer = state.footer_state();
    let mut actions = row![].spacing(8);
    match footer {
        FooterState::Downloading { .. }
        | FooterState::Installing { .. }
        | FooterState::Overdue { .. } => {
            actions = actions.push(
                text(footer.label(state.sandboxed).unwrap_or_default())
                    .size(12)
                    .color(p.text_secondary),
            );
        }
        _ if status.install_supported && latest.asset.is_some() => {
            let busy = state.install_pending || state.install_in_progress();
            let label = install_label(
                matches!(footer, FooterState::Failed { .. }),
                state.sandboxed,
            );
            actions = actions.push(action_button(
                p,
                if state.install_pending {
                    "Preparing..."
                } else {
                    label
                },
                ButtonKind::Primary,
                (!busy).then(|| Message::Install(latest.version.clone())),
            ));
        }
        _ => {}
    }
    if !latest.release_page_url.is_empty() {
        actions = actions.push(action_button(
            p,
            if state.sandboxed {
                "Open release page"
            } else {
                "What's new"
            },
            ButtonKind::Ghost,
            Some(Message::OpenReleasePage(latest.release_page_url.clone())),
        ));
    }
    block = block.push(actions);
    if state.sandboxed {
        block = block.push(text(SERVICE_ONLY).size(12).color(p.text_secondary));
    }
    if let FooterState::Failed { advice, .. } = &footer {
        block = block.push(failure_line(advice, p));
    }
    if let Some(error) = &state.install_error {
        block = block.push(failure_line(error, p));
    }
    block.into()
}

/// Automatic-check and auto-install switches plus the "Install updates only between" window.
pub fn form<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let editable = state.settings.is_some() && !state.save_pending;
    let settings = state.settings.unwrap_or_default();

    let check = toggle(p, settings.check_enabled)
        .label("Check for updates automatically")
        .size(18)
        .text_size(13)
        .on_toggle_maybe(editable.then_some(Message::SetCheckEnabled));
    let auto = toggle(p, settings.auto_update)
        .label(if state.sandboxed {
            "Install service updates automatically"
        } else {
            "Install updates automatically"
        })
        .size(18)
        .text_size(13)
        .on_toggle_maybe(editable.then_some(Message::SetAutoUpdate));

    let (start, end) = state.hours_text();
    let start_check = validate_time_input(&start);
    let end_check = validate_time_input(&end);
    let hours_valid = start_check.valid && end_check.valid;

    let time_field = |value: &str, on_input: fn(String) -> Message| {
        let mut input = text_input("HH:MM", value)
            .size(13)
            .width(90)
            .style(p.text_input());
        if state.settings.is_some() {
            input = input
                .on_input(on_input)
                .on_submit_maybe((hours_valid && editable).then_some(Message::SaveHours));
        }
        input
    };
    let save = action_button(
        p,
        if state.save_pending {
            "Saving..."
        } else {
            "Save"
        },
        ButtonKind::Primary,
        (hours_valid && editable).then_some(Message::SaveHours),
    );

    let interval = state.interval_text();
    let interval_check = validate_interval_input(&interval);
    let interval_active = editable && settings.check_enabled;
    let mut interval_input = text_input("12", &interval)
        .size(13)
        .width(60)
        .style(p.text_input());
    if interval_active {
        interval_input = interval_input
            .on_input(Message::IntervalEdited)
            .on_submit_maybe(interval_check.valid.then_some(Message::SaveInterval));
    }
    let save_interval = action_button(
        p,
        "Save",
        ButtonKind::Primary,
        (interval_active && interval_check.valid).then_some(Message::SaveInterval),
    );

    let mut form = column![
        check,
        row![
            text("Check for updates every").size(13),
            interval_input,
            text("hours").size(13),
            save_interval,
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        auto,
        text(if state.sandboxed {
            "Installing may restart the Arcane Uplink service."
        } else {
            "Installing may restart Arcane Uplink."
        })
        .size(12)
        .color(p.text_secondary),
        text("Install updates only between")
            .size(13)
            .color(p.text_secondary),
        row![
            text("Start").size(13),
            time_field(&start, Message::StartEdited),
            text("End").size(13),
            time_field(&end, Message::EndEdited),
            save,
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        text("Automatic installs wait for this time window (this computer's time).")
            .size(12)
            .color(p.text_secondary),
    ]
    .spacing(10);
    if !interval_check.valid {
        form = form.push(
            text(interval_check.error.unwrap_or_default())
                .size(12)
                .color(p.danger),
        );
    }
    if !hours_valid {
        form = form.push(
            text(start_check.error.or(end_check.error).unwrap_or_default())
                .size(12)
                .color(p.danger),
        );
    }
    if let Some(error) = &state.save_error {
        form = form.push(failure_line(error, p));
    }
    form.into()
}

fn failure_line<'a>(message: &str, p: crate::theme::Palette) -> Element<'a, Message> {
    row![
        Badge::new("Failed").tone(Tone::Danger).view(p),
        text(message.to_owned()).size(12).color(p.danger),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_update_says_whether_it_was_installed() {
        let mut last = InstallOutcome {
            version: "1.1.0".into(),
            from_version: "1.0.0".into(),
            succeeded: true,
            started_at_unix_ms: 1,
            finished_at_unix_ms: 1_700_000_000_000,
        };
        assert!(last_install_text(&last, false).starts_with("Last update: 1.0.0 to 1.1.0, "));
        assert!(last_install_text(&last, true).starts_with("Last service update: 1.0.0 to 1.1.0, "));
        last.succeeded = false;
        assert!(
            last_install_text(&last, false).starts_with("Last update: 1.1.0 was not installed, ")
        );
    }

    #[test]
    fn an_update_that_leaves_the_app_is_named_for_the_service() {
        assert_eq!(install_label(false, false), "Install update");
        assert_eq!(install_label(false, true), "Install service update");
        assert_eq!(install_label(true, true), "Retry service install");
        assert_eq!(version_text("1.2.0", true), "Service version: 1.2.0");
        assert_eq!(version_text("1.2.0", false), "Current version: 1.2.0");
    }

    #[test]
    fn restarting_is_offered_only_where_a_new_version_can_appear() {
        assert!(offers_restart(true, false));
        assert!(!offers_restart(true, true));
        assert!(!offers_restart(false, false));
    }

    #[test]
    fn unavailable_text_has_no_brackets() {
        let text = unavailable_text(crate::copy::NOT_CONNECTED);
        assert_eq!(
            text,
            "Update settings are unavailable. Not connected to the Arcane Uplink service. The main window says how to fix this."
        );
        assert!(!text.contains('('));
    }
}
