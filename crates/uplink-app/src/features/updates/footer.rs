//! Sidebar footer: offers the update, then follows the agent-driven install.

use iced::widget::{column, progress_bar, space, text};
use iced::{Element, Length};
use uplink_proto::updates::{InstallState, UpdateStatus};

use super::{Message, State};
use crate::kit::focus_button::focus_button;
use crate::kit::tooltip::Tooltip;
use crate::shell::ctx::ViewCtx;
use crate::theme::ButtonKind;

/// What the footer shows. Nothing is shown while the latest release is unknown, equal or older:
/// the agent's own `update_available` is the only comparison, so "up to date" is never guessed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FooterState {
    Hidden,
    Available { version: String },
    Downloading { version: String },
    Installing { version: String },
    Failed { version: String, reason: String },
}

impl FooterState {
    pub fn from_status(status: Option<&UpdateStatus>) -> Self {
        let Some(status) = status else {
            return Self::Hidden;
        };
        let Some(latest) = status.latest.as_ref().filter(|l| l.update_available) else {
            return Self::Hidden;
        };
        match &status.install {
            InstallState::Idle => Self::Available {
                version: latest.version.clone(),
            },
            InstallState::Downloading { version } => Self::Downloading {
                version: version.clone(),
            },
            InstallState::Installing { version } => Self::Installing {
                version: version.clone(),
            },
            InstallState::Failed { version, reason } => Self::Failed {
                version: version.clone(),
                reason: reason.clone(),
            },
        }
    }

    /// One-line summary for the sidebar slot; `None` hides it.
    pub fn label(&self) -> Option<String> {
        match self {
            Self::Hidden => None,
            Self::Available { version } => Some(format!("Update to v{version}")),
            Self::Downloading { version } => Some(format!("Downloading v{version}...")),
            Self::Installing { version } => Some(format!("Installing v{version}...")),
            Self::Failed { version, .. } => Some(format!("Update to v{version} failed")),
        }
    }
}

/// Plain wording for an install failure. The agent's reason is raw error text and is already
/// in the service log, so it is mapped to a known cause instead of being shown.
pub fn plain_failure(reason: &str) -> &'static str {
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
    if footer == FooterState::Hidden {
        return space().into();
    }
    let collapsed = ctx.config.sidebar_collapsed;
    let label = footer.label().unwrap_or_default();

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
        FooterState::Downloading { .. } | FooterState::Installing { .. } => {
            body = body.push(text(if collapsed { "...".into() } else { label }).size(12));
            if matches!(footer, FooterState::Downloading { .. }) && !collapsed {
                body = body.push(
                    progress_bar(0.0..=1.0, state.sweep(ctx))
                        .girth(4)
                        .style(p.progress(p.accent)),
                );
            }
        }
        FooterState::Failed { version, reason } => {
            if !collapsed {
                body = body.push(
                    text(format!(
                        "Update to v{version} failed. {} Try again.",
                        plain_failure(reason)
                    ))
                    .size(11)
                    .color(p.danger),
                );
            }
            let retry = focus_button(
                p,
                text(if collapsed { "!" } else { "Retry" })
                    .size(13)
                    .center(),
            )
            .width(Length::Fill)
            .padding([6, 10])
            .style(p.button(ButtonKind::Ghost))
            .on_press_maybe((!state.install_pending).then(|| Message::Install(version.clone())));
            body = body.push(if collapsed {
                Tooltip::new(retry, "Retry update").view(p)
            } else {
                retry.into()
            });
            if let Some(error) = &state.install_error {
                body = body.push(text(error.clone()).size(11).color(p.danger));
            }
        }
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
        assert_eq!(footer.label().as_deref(), Some("Update to v1.1.0"));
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
            FooterState::from_status(Some(&status(true, downloading))).label(),
            Some("Downloading v1.1.0...".into())
        );
        assert_eq!(
            FooterState::from_status(Some(&status(true, installing))).label(),
            Some("Installing v1.1.0...".into())
        );
        assert!(matches!(
            FooterState::from_status(Some(&status(true, failed))),
            FooterState::Failed { reason, .. } if reason == "bad signature"
        ));
    }
}
