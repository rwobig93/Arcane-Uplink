//! Sidebar footer: offers the update, then follows the agent-driven install.

use iced::widget::{column, progress_bar, space, text};
use iced::{Element, Length};
use uplink_proto::updates::{InstallFailure, InstallState, UpdateStatus};

use super::{Message, State};
use crate::kit::focus_button::focus_button;
use crate::kit::tooltip::Tooltip;
use crate::shell::ctx::ViewCtx;
use crate::theme::ButtonKind;

/// What the footer shows. Nothing is shown while the latest release is unknown, equal or older:
/// the agent's own `update_available` is the only comparison, so "up to date" is never guessed.
/// A running installer always shows; `Overdue` is one that takes longer than usual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FooterState {
    Hidden,
    Available { version: String },
    Downloading { version: String },
    Installing { version: String },
    Overdue { version: String },
    Failed { version: String, advice: String },
}

impl FooterState {
    pub fn from_status(status: Option<&UpdateStatus>) -> Self {
        let Some(status) = status else {
            return Self::Hidden;
        };
        let latest = status.latest.as_ref().filter(|l| l.update_available);
        match (&status.install, latest) {
            // Known without a check: the service may have restarted meanwhile.
            (InstallState::Installing { version }, _) if status.install_overdue => Self::Overdue {
                version: version.clone(),
            },
            (InstallState::Installing { version }, _) => Self::Installing {
                version: version.clone(),
            },
            (_, None) => Self::Hidden,
            (InstallState::Idle, Some(latest)) => Self::Available {
                version: latest.version.clone(),
            },
            (InstallState::Downloading { version }, Some(_)) => Self::Downloading {
                version: version.clone(),
            },
            (InstallState::Failed { version, reason }, Some(_)) => Self::Failed {
                version: version.clone(),
                advice: failure_advice(status.install_failure, reason),
            },
        }
    }

    /// One-line summary for the sidebar slot; `None` hides it. `service_only`: the update
    /// leaves the app as it is, as in a Flatpak, so the line names the service.
    pub fn label(&self, service_only: bool) -> Option<String> {
        let service = if service_only { "service " } else { "" };
        match self {
            Self::Hidden => None,
            Self::Available { version } => Some(format!("Update {service}to v{version}")),
            Self::Downloading { version } => Some(format!("Downloading {service}v{version}...")),
            Self::Installing { version } => Some(format!("Installing {service}v{version}...")),
            Self::Overdue { version } => Some(format!("Still installing {service}v{version}...")),
            Self::Failed { version, .. } => Some(format!("Update {service}to v{version} failed")),
        }
    }
}

const OVERDUE_SUMMARY: &str =
    "This takes longer than usual. Open Settings > Updates to see what to do.";

/// What an overdue install means and what to do; [`STATUS_COMMAND`] follows it.
pub const OVERDUE_ADVICE: &str =
    "The update is still being installed, which takes longer than usual. Another package manager \
     may be at work, such as the system's automatic updates. Let it finish, then this update \
     continues. The installation is not stopped, because that could damage the installed \
     packages. To see what it is doing, run this command in a terminal:";

/// Shows the state and the last output of the update helper (Linux, the only
/// system whose service reports an overdue install).
pub const STATUS_COMMAND: &str = "systemctl status arcane-uplink-update";

/// What went wrong with an install and what to do next. The agent's `reason` is raw error text
/// and is already in the service log, so it is never shown.
pub fn failure_advice(failure: InstallFailure, reason: &str) -> String {
    match failure {
        InstallFailure::Download => {
            "The download did not finish. Check the internet connection and try again."
        }
        InstallFailure::Certificates => {
            "The system certificate store is missing. Install the ca-certificates package, restart the service and try again."
        }
        InstallFailure::Verification => {
            "The download did not pass verification, so it was not installed. Try again later."
        }
        InstallFailure::Storage => {
            "The update could not be saved to disk. Free up disk space and try again."
        }
        InstallFailure::NotReady => {
            "The installer could not be started. Restart this computer and try again."
        }
        InstallFailure::NotAllowed => {
            "This system does not let the service install updates. Download the new version from the release page and install it yourself."
        }
        InstallFailure::Installer => {
            "The installer stopped with an error. Try again, or download the new version from the release page and install it yourself."
        }
        InstallFailure::NotInstalled => {
            "The installer ran, but the version did not change. Try again, or download the new version from the release page and install it yourself."
        }
        InstallFailure::Unknown => return format!("{} Try again.", plain_failure(reason)),
    }
    .to_owned()
}

/// The release page, when the only way forward is to install by hand.
fn manual_install_page(status: Option<&UpdateStatus>) -> Option<String> {
    let status = status.filter(|s| s.install_failure == InstallFailure::NotAllowed)?;
    let page = &status.latest.as_ref()?.release_page_url;
    (!page.is_empty()).then(|| page.clone())
}

/// The release page to get a new app from, when the update offered here leaves the app as it
/// is and no other button already opens that page.
fn app_page(status: Option<&UpdateStatus>, service_only: bool) -> Option<String> {
    if !service_only || manual_install_page(status).is_some() {
        return None;
    }
    let page = &status?.latest.as_ref()?.release_page_url;
    (!page.is_empty()).then(|| page.clone())
}

/// What the footer says about a Flatpak's own app, and the page it links: the app is behind the
/// service, or the update offered here leaves it as it is. No link while the retry button
/// already opens the release page.
fn app_footer(state: &State) -> (Option<String>, Option<String>) {
    let status = state.status.as_ref();
    let notice = state.app_notice();
    let page = if notice.is_some() && manual_install_page(status).is_none() {
        Some(state.release_page())
    } else {
        app_page(status, state.sandboxed)
    };
    let line = notice.or_else(|| {
        page.is_some()
            .then(|| "The Flatpak app updates separately.".to_owned())
    });
    (line, page)
}

/// Wording for a failure whose kind the agent did not report (1.4.0 and older).
fn plain_failure(reason: &str) -> &'static str {
    let reason = reason.to_ascii_lowercase();
    if ["sha256", "signature", "checksum", "verif"]
        .iter()
        .any(|k| reason.contains(k))
    {
        "The download did not pass verification."
    } else if ["download", "network", "connect", "timed out", "dns"]
        .iter()
        .any(|k| reason.contains(k))
    {
        "The download did not finish."
    } else {
        "The service could not install the update."
    }
}

/// Plain wording for a failed update check, mapped from the agent's raw error text.
pub fn plain_check_error(reason: &str) -> &'static str {
    let reason = reason.to_ascii_lowercase();
    if ["signature", "verif", "sha256", "checksum"]
        .iter()
        .any(|k| reason.contains(k))
    {
        "The update information did not pass verification."
    } else if [
        "network",
        "dns",
        "timed out",
        "timeout",
        "connect",
        "resolve",
        "unreachable",
    ]
    .iter()
    .any(|k| reason.contains(k))
    {
        "Could not reach the update server."
    } else {
        "The update check did not finish."
    }
}

pub fn view<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let footer = state.footer_state();
    let collapsed = ctx.config.sidebar_collapsed;
    let (app_line, page) = app_footer(state);
    if footer == FooterState::Hidden && (collapsed || app_line.is_none()) {
        return space().into();
    }
    let label = footer.label(state.sandboxed).unwrap_or_default();

    let mut body = column![].spacing(6).width(Length::Fill);
    match &footer {
        FooterState::Hidden => {}
        FooterState::Available { version } => {
            let caption = if state.install_pending {
                "Preparing...".to_owned()
            } else if collapsed {
                "\u{2191}".to_owned()
            } else {
                label
            };
            let action = focus_button(p, text(caption).size(13).center())
                .width(Length::Fill)
                .padding([6, 10])
                .style(p.button(ButtonKind::Primary))
                .on_press_maybe(
                    (!state.install_pending).then(|| Message::Install(version.clone())),
                );
            body = body.push(action);
            if let Some(error) = &state.install_error {
                body = body.push(text(error.clone()).size(11).color(p.danger));
            }
        }
        FooterState::Downloading { .. }
        | FooterState::Installing { .. }
        | FooterState::Overdue { .. } => {
            body = body.push(text(if collapsed { "...".into() } else { label }).size(12));
            if matches!(footer, FooterState::Downloading { .. }) && !collapsed {
                body = body.push(
                    progress_bar(0.0..=1.0, state.sweep(ctx))
                        .girth(4)
                        .style(p.progress(p.accent)),
                );
            }
            if matches!(footer, FooterState::Overdue { .. }) && !collapsed {
                body = body.push(text(OVERDUE_SUMMARY).size(11).color(p.text_secondary));
            }
        }
        FooterState::Failed { version, advice } => {
            if !collapsed {
                body = body.push(text(format!("{label}. {advice}")).size(11).color(p.danger));
            }
            let (caption, tooltip, press) = match manual_install_page(state.status.as_ref()) {
                Some(page) => (
                    "Open release page",
                    "Open the release page",
                    Some(Message::OpenReleasePage(page)),
                ),
                None => (
                    "Retry",
                    "Retry update",
                    (!state.install_pending).then(|| Message::Install(version.clone())),
                ),
            };
            let action = focus_button(
                p,
                text(if collapsed { "!" } else { caption })
                    .size(13)
                    .center(),
            )
            .width(Length::Fill)
            .padding([6, 10])
            .style(p.button(ButtonKind::Ghost))
            .on_press_maybe(press);
            body = body.push(if collapsed {
                Tooltip::new(action, tooltip).view(p)
            } else {
                action.into()
            });
            if let Some(error) = &state.install_error {
                body = body.push(text(error.clone()).size(11).color(p.danger));
            }
        }
    }
    if let Some(line) = app_line.filter(|_| !collapsed) {
        body = body.push(text(line).size(11).color(p.text_secondary));
    }
    if let Some(page) = page.filter(|_| !collapsed) {
        body = body.push(
            focus_button(p, text("Get the app").size(13).center())
                .width(Length::Fill)
                .padding([6, 10])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::OpenReleasePage(page)),
        );
    }
    body.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::updates::ReleaseInfo;

    fn status(update_available: bool, install: InstallState) -> UpdateStatus {
        UpdateStatus {
            current: "1.0.0".into(),
            latest: Some(ReleaseInfo {
                version: "1.1.0".into(),
                update_available,
                ..ReleaseInfo::default()
            }),
            install,
            ..UpdateStatus::default()
        }
    }

    #[test]
    fn hidden_while_unknown_or_current() {
        assert_eq!(FooterState::from_status(None), FooterState::Hidden);
        assert_eq!(
            FooterState::from_status(Some(&UpdateStatus::default())),
            FooterState::Hidden
        );
        assert_eq!(
            FooterState::from_status(Some(&status(false, InstallState::Idle))),
            FooterState::Hidden
        );
    }

    #[test]
    fn offers_the_newer_release() {
        let footer = FooterState::from_status(Some(&status(true, InstallState::Idle)));
        assert_eq!(
            footer,
            FooterState::Available {
                version: "1.1.0".into()
            }
        );
        assert_eq!(footer.label(false).as_deref(), Some("Update to v1.1.0"));
    }

    #[test]
    fn failure_reasons_are_mapped_to_plain_wording() {
        assert_eq!(
            plain_failure("sha256 mismatch for pkg"),
            "The download did not pass verification."
        );
        assert_eq!(
            plain_failure("download error: connection reset"),
            "The download did not finish."
        );
        assert_eq!(
            plain_failure("helper exited with code 3"),
            "The service could not install the update."
        );
    }

    #[test]
    fn every_reported_failure_has_its_own_text_and_a_next_step() {
        let kinds = [
            InstallFailure::Download,
            InstallFailure::Certificates,
            InstallFailure::Verification,
            InstallFailure::Storage,
            InstallFailure::NotReady,
            InstallFailure::NotAllowed,
            InstallFailure::Installer,
            InstallFailure::NotInstalled,
        ];
        let texts: std::collections::BTreeSet<_> = kinds
            .into_iter()
            .map(|kind| failure_advice(kind, "raw sha256 text"))
            .collect();
        assert_eq!(texts.len(), kinds.len());
        for text in texts {
            assert!(!text.contains("raw"), "{text}");
            assert!(
                text.contains("ry again") || text.contains("install it yourself"),
                "{text}"
            );
        }
    }

    /// The refusal text of an Ubuntu 22.04 agent, which mentions a downloaded package.
    const REFUSED: &str = "starting arcane-uplink-update.service was refused: polkit 0.105 \
                           ignores .rules files - install the already-downloaded package";

    #[test]
    fn a_refused_start_advises_a_manual_install() {
        let mut status = status(
            true,
            InstallState::Failed {
                version: "1.1.0".into(),
                reason: REFUSED.into(),
            },
        );
        status.install_failure = InstallFailure::NotAllowed;
        let FooterState::Failed { advice, .. } = FooterState::from_status(Some(&status)) else {
            panic!("a failed install shows as failed");
        };
        assert!(advice.contains("release page"), "{advice}");
        assert!(advice.contains("install it yourself"), "{advice}");
        assert!(!advice.contains("did not finish"), "{advice}");

        assert_eq!(manual_install_page(Some(&status)), None, "no page known");
        let latest = status.latest.as_mut().unwrap();
        latest.release_page_url = "https://example.test/1.1.0".into();
        assert_eq!(
            manual_install_page(Some(&status)).as_deref(),
            Some("https://example.test/1.1.0")
        );
        status.install_failure = InstallFailure::Installer;
        assert_eq!(manual_install_page(Some(&status)), None, "retry instead");
    }

    #[test]
    fn only_an_agent_that_reports_no_kind_is_read_by_keywords() {
        assert_eq!(
            failure_advice(InstallFailure::Unknown, "sha256 mismatch for pkg"),
            "The download did not pass verification. Try again."
        );
        assert!(
            failure_advice(InstallFailure::Installer, "sha256 mismatch for pkg")
                .starts_with("The installer stopped")
        );
    }

    #[test]
    fn check_errors_are_mapped_to_plain_wording() {
        assert_eq!(
            plain_check_error("error sending request: dns error: failed to lookup"),
            "Could not reach the update server."
        );
        assert_eq!(
            plain_check_error("operation timed out"),
            "Could not reach the update server."
        );
        assert_eq!(
            plain_check_error("manifest signature invalid"),
            "The update information did not pass verification."
        );
        assert_eq!(
            plain_check_error("unexpected status 500"),
            "The update check did not finish."
        );
    }

    #[test]
    fn an_overdue_install_is_still_installing_and_never_failed() {
        let mut overdue = status(
            true,
            InstallState::Installing {
                version: "1.1.0".into(),
            },
        );
        overdue.install_overdue = true;
        for latest in [overdue.latest.take(), None] {
            overdue.latest = latest;
            let footer = FooterState::from_status(Some(&overdue));
            assert_eq!(
                footer.label(false).as_deref(),
                Some("Still installing v1.1.0..."),
                "also before the first check of a restarted service"
            );
        }
        for text in [OVERDUE_ADVICE, OVERDUE_SUMMARY] {
            assert!(text.contains("longer than usual"), "{text}");
            assert!(!text.contains("fail"), "{text}");
        }
    }

    #[test]
    fn an_update_that_leaves_the_app_names_the_service_and_links_the_app() {
        let footer = FooterState::from_status(Some(&status(true, InstallState::Idle)));
        assert_eq!(
            footer.label(true).as_deref(),
            Some("Update service to v1.1.0")
        );
        let mut status = status(true, InstallState::Idle);
        assert_eq!(app_page(Some(&status), true), None, "no page known");
        status.latest.as_mut().unwrap().release_page_url = "https://example.test/1.1.0".into();
        assert_eq!(app_page(Some(&status), false), None);
        assert_eq!(
            app_page(Some(&status), true).as_deref(),
            Some("https://example.test/1.1.0")
        );
        status.install_failure = InstallFailure::NotAllowed;
        assert_eq!(app_page(Some(&status), true), None, "one button is enough");
    }

    #[test]
    fn a_current_service_still_tells_a_flatpak_that_its_app_is_old() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let ctx = crate::shell::ctx::AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        state.sandboxed = true;
        assert_eq!(app_footer(&state), (None, None));
        state.newer_service = Some("999.0.0".into());
        state.status = Some(status(false, InstallState::Idle));
        let (line, page) = app_footer(&state);
        assert!(line.is_some_and(|line| line.contains("v999.0.0")));
        assert!(page.is_some_and(|page| page.ends_with("/releases")));
    }

    #[test]
    fn follows_the_install_state_machine() {
        let downloading = InstallState::Downloading {
            version: "1.1.0".into(),
        };
        let installing = InstallState::Installing {
            version: "1.1.0".into(),
        };
        let failed = InstallState::Failed {
            version: "1.1.0".into(),
            reason: "bad signature".into(),
        };
        assert_eq!(
            FooterState::from_status(Some(&status(true, downloading))).label(false),
            Some("Downloading v1.1.0...".into())
        );
        assert_eq!(
            FooterState::from_status(Some(&status(true, installing))).label(false),
            Some("Installing v1.1.0...".into())
        );
        assert!(matches!(
            FooterState::from_status(Some(&status(true, failed))),
            FooterState::Failed { advice, .. } if advice.contains("verification")
        ));
    }
}
