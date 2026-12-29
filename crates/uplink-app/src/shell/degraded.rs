//! Degraded-mode derivation and the banner shown above every route while no agent is connected.

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Color, Element, Length, Task};
use uplink_core::flatpak::Flatpak;
use uplink_proto::client::ConnectionStatus;
use uplink_proto::handshake::OutdatedSide;
use uplink_proto::transport::policy::EndpointProblem;

use super::ctx::AppCtx;
use super::Message;
use crate::kit::badge::{Badge, Tone};
use crate::kit::command_block::{self, CommandBlock};
use crate::kit::focus_button::focus_button;
use crate::kit::modal::Modal;
use crate::theme::{ButtonKind, Palette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DegradedReason {
    Connecting,
    Disconnected,
}

/// Pure function of the connection status. `Connecting` counts as degraded so every route
/// already explains the missing agent before the first connect succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DegradedMode {
    pub degraded: bool,
    pub reason: Option<DegradedReason>,
    /// Present only when disconnected and the client reported why.
    pub last_error: Option<String>,
    /// The service runs but the operating system refused this account access to it.
    pub access_denied: bool,
}

impl DegradedMode {
    pub fn derive(status: &ConnectionStatus) -> Self {
        match status {
            ConnectionStatus::Connected { .. } => Self {
                degraded: false,
                reason: None,
                last_error: None,
                access_denied: false,
            },
            ConnectionStatus::Connecting { .. } => Self {
                degraded: true,
                reason: Some(DegradedReason::Connecting),
                last_error: None,
                access_denied: false,
            },
            ConnectionStatus::Disconnected {
                last_error,
                access_denied,
                ..
            } => Self {
                degraded: true,
                reason: Some(DegradedReason::Disconnected),
                last_error: last_error.clone(),
                access_denied: *access_denied,
            },
        }
    }

    /// Which steps explain the failure.
    pub fn guidance_kind(&self) -> GuidanceKind {
        if self.access_denied {
            GuidanceKind::NoAccess
        } else if let Some(problem) = self.problem() {
            GuidanceKind::Problem(problem)
        } else if let Some(side) = self.outdated() {
            GuidanceKind::Outdated(side)
        } else {
            GuidanceKind::NotRunning
        }
    }

    /// The half to update when the service refused this app's protocol version.
    pub fn outdated(&self) -> Option<OutdatedSide> {
        self.last_error
            .as_deref()
            .and_then(OutdatedSide::from_error_text)
    }

    /// Why the app itself left the service alone, when it did.
    pub fn problem(&self) -> Option<EndpointProblem> {
        self.last_error
            .as_deref()
            .and_then(EndpointProblem::from_error_text)
    }
}

/// Why the app cannot use the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuidanceKind {
    /// The service is stopped or not installed.
    NotRunning,
    /// The service runs but this account may not use it.
    NoAccess,
    /// The app and the service are too many versions apart to talk.
    Outdated(OutdatedSide),
    /// The app does not trust what answers, or its sandbox hides the service.
    Problem(EndpointProblem),
}

/// Steps when the app itself left the service alone. `start` holds the commands that start the
/// service on this platform.
fn problem_guidance(problem: EndpointProblem, start: &'static [&'static str]) -> Guidance {
    match problem {
        EndpointProblem::Untrusted => Guidance {
            prose:
                "Another program answered in place of the Arcane Uplink service, so the app did \
                    not connect to it. Restart the computer, then open Arcane Uplink again. If \
                    this message stays, install the latest Arcane Uplink.",
            commands: &[],
        },
        EndpointProblem::UnsupportedFlatpak => Guidance {
            prose:
                "The way Flatpak is set up on this computer hides which account runs the Arcane \
                    Uplink service, so the app cannot verify it. Install Arcane Uplink from the \
                    deb or rpm package, or use the AppImage.",
            commands: &[],
        },
        EndpointProblem::FlatpakFolderMissing => Guidance {
            prose: "Install or start the service, then restart the app. If the service is \
                    installed, open a terminal and run the command below to start it.",
            commands: start,
        },
    }
}

/// Steps when the app and the service have no protocol version in common.
/// The installer or package updates both halves; a Flatpak and its service update separately.
fn outdated_guidance(side: OutdatedSide, platform: Platform) -> Guidance {
    match side {
        OutdatedSide::Service if platform == Platform::Flatpak => Guidance {
            prose: "The Arcane Uplink service is older than this app. Updating the Flatpak does \
                    not update the service. Install the latest Arcane Uplink deb or rpm package, \
                    then reopen the app.",
            commands: &[],
        },
        OutdatedSide::Service => Guidance {
            prose: "The Arcane Uplink service is older than this app. Install the latest \
                    Arcane Uplink, which updates the service too, then reopen the app.",
            commands: &[],
        },
        OutdatedSide::App if platform == Platform::Flatpak => Guidance {
            prose: "This app is older than the Arcane Uplink service. Updating the service does \
                    not update the Flatpak app. Install the latest Arcane Uplink Flatpak from \
                    the release page, then reopen the app.",
            commands: &[],
        },
        OutdatedSide::App => Guidance {
            prose: "This app is older than the Arcane Uplink service. Close Arcane Uplink and \
                    open it again. If this message stays, install the latest Arcane Uplink.",
            commands: &[],
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
    /// The app is a Flatpak on Linux; the service comes from the deb or rpm package.
    Flatpak,
    MacOs,
    Unknown,
}

impl Platform {
    pub fn current() -> Self {
        match std::env::consts::OS {
            "windows" => Self::Windows,
            "linux" if Flatpak::is_active() => Self::Flatpak,
            "linux" => Self::Linux,
            "macos" => Self::MacOs,
            _ => Self::Unknown,
        }
    }

    /// OS-specific steps to start the Arcane Uplink service.
    pub fn agent_install_guidance(self) -> Guidance {
        match self {
            Self::Windows => Guidance {
                prose: "Open the Start menu, search for Services, find \"Arcane Uplink Agent\" \
                        and choose Start. Or open PowerShell as administrator and run the \
                        command below. If the service is not listed, install Arcane Uplink again \
                        and keep the service option selected.",
                commands: &["Start-Service ArcaneUplinkAgent"],
            },
            Self::Linux => Guidance {
                prose: "Open a terminal and run the command below. If the system says the \
                        service does not exist, install the Arcane Uplink package again.",
                commands: &["sudo systemctl enable --now arcane-uplink-agent"],
            },
            Self::Flatpak => Guidance {
                prose: "Open a terminal and run the command below. If the system says the \
                        service does not exist, install the Arcane Uplink deb or rpm package.",
                commands: Self::Linux.agent_install_guidance().commands,
            },
            Self::MacOs | Self::Unknown => Guidance {
                prose: "Install and start the Arcane Uplink service for your system, then \
                        reopen Arcane Uplink.",
                commands: &[],
            },
        }
    }

    /// OS-specific steps when the service runs but this account cannot reach it.
    pub fn agent_access_guidance(self) -> Guidance {
        match self {
            Self::Linux => Guidance {
                prose: "The service is running, but your account is not in the arcane-uplink \
                        group. Run the first command to add your account. Then run the second \
                        command to open Arcane Uplink with the new access, or log out and back \
                        in.",
                commands: &[
                    "sudo usermod -aG arcane-uplink $USER",
                    "sg arcane-uplink -c uplink-ui",
                ],
            },
            Self::Flatpak => Guidance {
                prose: "The service is running, but your account is not in the arcane-uplink \
                        group. Run the command below to add your account, then log out and back \
                        in.",
                commands: &["sudo usermod -aG arcane-uplink $USER"],
            },
            Self::Windows | Self::MacOs | Self::Unknown => Guidance {
                prose: "The service is running, but your account is not allowed to use it. Ask \
                        an administrator to give your account access, then reopen Arcane Uplink.",
                commands: &[],
            },
        }
    }

    fn guidance(self, kind: GuidanceKind) -> Guidance {
        match kind {
            GuidanceKind::NotRunning => self.agent_install_guidance(),
            GuidanceKind::NoAccess => self.agent_access_guidance(),
            GuidanceKind::Outdated(side) => outdated_guidance(side, self),
            GuidanceKind::Problem(problem) => {
                problem_guidance(problem, self.agent_install_guidance().commands)
            }
        }
    }
}

/// Steps to fix a missing service: a paragraph, then commands to run in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guidance {
    pub prose: &'static str,
    /// One selectable block per command.
    pub commands: &'static [&'static str],
}

/// A command block message tagged with the block's position in [`GuidanceBlocks`].
pub type GuidanceMessage = (usize, command_block::Message);

/// Copy-ready command blocks for every [`GuidanceKind`]. The blocks sit in one list, the
/// not-running commands first. A missing Flatpak folder shows those same blocks; a
/// [`GuidanceMessage`] index is otherwise unique across kinds.
#[derive(Debug)]
pub struct GuidanceBlocks {
    platform: Platform,
    not_running: Guidance,
    no_access: Guidance,
    blocks: Vec<CommandBlock>,
}

impl GuidanceBlocks {
    pub fn for_platform(platform: Platform) -> Self {
        let not_running = platform.guidance(GuidanceKind::NotRunning);
        let no_access = platform.guidance(GuidanceKind::NoAccess);
        Self {
            platform,
            not_running,
            no_access,
            blocks: not_running
                .commands
                .iter()
                .chain(no_access.commands)
                .map(|command| CommandBlock::new(*command))
                .collect(),
        }
    }

    fn guidance(&self, kind: GuidanceKind) -> Guidance {
        match kind {
            GuidanceKind::NotRunning => self.not_running,
            GuidanceKind::NoAccess => self.no_access,
            GuidanceKind::Outdated(side) => outdated_guidance(side, self.platform),
            GuidanceKind::Problem(problem) => problem_guidance(problem, self.not_running.commands),
        }
    }

    /// Position of the first block of `kind` in the shared list, past the end
    /// for guidance without commands.
    fn first_block(&self, kind: GuidanceKind) -> usize {
        match kind {
            GuidanceKind::NotRunning
            | GuidanceKind::Problem(EndpointProblem::FlatpakFolderMissing) => 0,
            GuidanceKind::NoAccess => self.not_running.commands.len(),
            GuidanceKind::Outdated(_) | GuidanceKind::Problem(_) => self.blocks.len(),
        }
    }

    /// Writes a copied command to the clipboard and confirms it with a toast.
    pub fn update(
        &mut self,
        (index, message): GuidanceMessage,
        ctx: &mut AppCtx,
    ) -> Task<GuidanceMessage> {
        let Some(copied) = self
            .blocks
            .get_mut(index)
            .and_then(|block| block.update(message))
        else {
            return Task::none();
        };
        ctx.toast(copied.toast());
        copied.write()
    }

    /// The prose for `kind` in `prose_color`, then one block per command.
    pub fn view<'a>(
        &'a self,
        kind: GuidanceKind,
        prose_color: Color,
        p: Palette,
    ) -> Element<'a, GuidanceMessage> {
        let guidance = self.guidance(kind);
        let first = self.first_block(kind);
        let mut body = column![text(guidance.prose).size(13).color(prose_color)].spacing(8);
        for offset in 0..guidance.commands.len() {
            let index = first + offset;
            body = body.push(
                self.blocks[index]
                    .view(p)
                    .map(move |message| (index, message)),
            );
        }
        body.into()
    }
}

/// Title of the dialog that explains how to start the service.
pub const GUIDANCE_TITLE: &str = "How to fix this";

/// The dialog's first line: what the missing service means for what the app shows.
fn guidance_summary(kind: GuidanceKind, platform: Platform) -> &'static str {
    if platform == Platform::Flatpak {
        return match kind {
            GuidanceKind::NotRunning => {
                "The Arcane Uplink service is not running. The Flatpak app needs it to show this \
                 computer's data."
            }
            GuidanceKind::NoAccess | GuidanceKind::Problem(_) => {
                "The app cannot use the Arcane Uplink service. The Flatpak app needs it to show \
                 this computer's data."
            }
            GuidanceKind::Outdated(_) => {
                "The app and the Arcane Uplink service are different versions, so the app cannot \
                 show this computer's data."
            }
        };
    }
    match kind {
        GuidanceKind::NotRunning => {
            "The Arcane Uplink service is not running, so the app shows limited data."
        }
        GuidanceKind::NoAccess | GuidanceKind::Problem(_) => {
            "The app cannot use the Arcane Uplink service, so it shows limited data."
        }
        GuidanceKind::Outdated(_) => {
            "The app and the Arcane Uplink service are different versions, so the app shows \
             limited data."
        }
    }
}

/// Dialog over `base` with the steps in `blocks` for `kind`; `close` is sent when it is dismissed and
/// `on_block` wraps the command block messages.
pub fn guidance_modal<'a>(
    base: Element<'a, Message>,
    blocks: &'a GuidanceBlocks,
    kind: GuidanceKind,
    on_block: fn(GuidanceMessage) -> Message,
    close: Message,
    p: Palette,
) -> Element<'a, Message> {
    let summary = guidance_summary(kind, blocks.platform);
    let body = column![
        text(summary).size(13).color(p.text),
        blocks.view(kind, p.text_secondary, p).map(on_block),
    ]
    .spacing(10);
    let footer = row![
        space().width(Length::Fill),
        focus_button(p, text("Close").size(13))
            .padding([5, 14])
            .style(p.button(ButtonKind::Ghost))
            .on_press(close.clone()),
    ];
    Modal::new(base, body, close)
        .title(GUIDANCE_TITLE)
        .footer(footer)
        .view(p)
}

/// A sentence for the reason the client reports. The raw text stays in the client's debug log.
fn plain_reason(raw: &str) -> &'static str {
    if raw.starts_with("transport error") {
        "The service is not running or is not installed."
    } else if raw.contains("timed out") {
        "The service did not answer in time."
    } else if raw.contains("closed") {
        "The connection to the service was lost."
    } else {
        "The app could not connect to the service."
    }
}

/// Wording of the banner for the current state.
struct BannerText {
    headline: &'static str,
    detail: &'static str,
    badge: &'static str,
    tone: Tone,
    /// Whether the user has something to fix; false while the service is connecting or restarting.
    fixable: bool,
}

/// The banner's detail in a Flatpak, which shows nothing of the computer without the service and
/// so must not promise limited data. `None` keeps the usual detail.
fn flatpak_detail(info: &DegradedMode) -> Option<&'static str> {
    const NEEDS_SERVICE: &str =
        "The Flatpak app needs the Arcane Uplink service to show this computer's data.";
    if info.reason == Some(DegradedReason::Connecting) {
        return Some("This computer's data appears once the connection is established.");
    }
    if info.access_denied {
        return Some(NEEDS_SERVICE);
    }
    match (info.problem(), info.outdated()) {
        (Some(EndpointProblem::Untrusted), _) => Some(
            "Another program answered in place of the service, so the app did not connect to it.",
        ),
        (Some(EndpointProblem::UnsupportedFlatpak), _) => Some(
            "The app cannot verify the service here. Use the deb, rpm or AppImage version of \
             Arcane Uplink instead.",
        ),
        (Some(EndpointProblem::FlatpakFolderMissing), _) => None,
        (None, Some(OutdatedSide::Service)) => Some(
            "The service is older than this app. Install the latest Arcane Uplink deb or rpm \
             package to update it.",
        ),
        (None, Some(OutdatedSide::App)) => Some(
            "The service is newer than this app. Install the latest Arcane Uplink Flatpak from the \
             release page.",
        ),
        (None, None) => Some(NEEDS_SERVICE),
    }
}

fn banner_text(info: &DegradedMode, restarting: bool, platform: Platform) -> Option<BannerText> {
    let reason = info.reason?;
    if restarting {
        return Some(BannerText {
            headline: "Restarting the Arcane Uplink service...",
            detail: "Monitoring resumes when the service is back.",
            badge: "Restarting",
            tone: Tone::Info,
            fixable: false,
        });
    }
    let mut shown = if reason == DegradedReason::Connecting {
        BannerText {
            headline: "Connecting to the Arcane Uplink service...",
            detail: "Showing limited data until the connection is established.",
            badge: "Connecting",
            tone: Tone::Info,
            fixable: false,
        }
    } else if info.access_denied {
        BannerText {
            headline: "No access to the Arcane Uplink service",
            detail: "Limited mode: only basic data is shown until your account has access.",
            badge: "Limited mode",
            tone: Tone::Warning,
            fixable: true,
        }
    } else if let Some(problem) = info.problem() {
        BannerText {
            headline: match problem {
                EndpointProblem::Untrusted => "The Arcane Uplink service could not be verified",
                EndpointProblem::UnsupportedFlatpak => "This Flatpak setup is not supported",
                EndpointProblem::FlatpakFolderMissing => {
                    "Not connected to the Arcane Uplink service"
                }
            },
            detail: match problem {
                EndpointProblem::Untrusted => {
                    "Limited mode: another program answered in place of the service, so the app \
                     did not connect to it."
                }
                EndpointProblem::UnsupportedFlatpak => {
                    "Limited mode: the app cannot verify the service here. Use the deb, rpm or \
                     AppImage version of Arcane Uplink instead."
                }
                EndpointProblem::FlatpakFolderMissing => {
                    "Install or start the service, then restart the app."
                }
            },
            badge: "Limited mode",
            tone: Tone::Warning,
            fixable: true,
        }
    } else if let Some(side) = info.outdated() {
        BannerText {
            headline: match side {
                OutdatedSide::Service => "The Arcane Uplink service needs an update",
                OutdatedSide::App => "This app needs an update",
            },
            detail: match side {
                OutdatedSide::Service => {
                    "Limited mode: the service is older than this app. Install the latest \
                     Arcane Uplink to update it."
                }
                OutdatedSide::App => {
                    "Limited mode: the service is newer than this app. Restart the app or \
                     install the latest Arcane Uplink."
                }
            },
            badge: "Limited mode",
            tone: Tone::Warning,
            fixable: true,
        }
    } else {
        BannerText {
            headline: "Not connected to the Arcane Uplink service",
            detail: "Limited mode: only basic data is shown until the service is running.",
            badge: "Limited mode",
            tone: Tone::Warning,
            fixable: true,
        }
    };
    if platform == Platform::Flatpak {
        if shown.badge == "Limited mode" {
            shown.badge = "Not connected";
        }
        shown.detail = flatpak_detail(info).unwrap_or(shown.detail);
    }
    Some(shown)
}

/// `None` while connected.
pub fn banner<'a>(
    info: &DegradedMode,
    restarting: bool,
    p: Palette,
) -> Option<Element<'a, Message>> {
    let text_of = banner_text(info, restarting, Platform::current())?;
    let no_access = text_of.fixable && info.access_denied;

    let mut body = column![
        text(text_of.headline).size(14).color(p.text),
        text(text_of.detail).size(12).color(p.text_secondary),
    ]
    .spacing(2)
    .width(Length::Fill);
    if let Some(error) = info.last_error.as_deref().filter(|_| {
        text_of.fixable && !no_access && info.outdated().is_none() && info.problem().is_none()
    }) {
        body = body.push(text(plain_reason(error)).size(12).color(p.text_muted));
    }

    let badge = Badge::new(text_of.badge).tone(text_of.tone).view(p);
    let mut content = row![badge, body].spacing(12).align_y(Alignment::Center);
    if text_of.fixable {
        content = content.push(
            focus_button(p, text("How to fix this").size(12))
                .padding([4, 10])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::Guidance(true)),
        );
    }

    let accent = text_of.tone.color(&p);
    Some(
        container(content)
            .width(Length::Fill)
            .padding([10, 14])
            .style(p.tinted(accent))
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_degraded_once_connected() {
        let status = ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "0.1.0".into(),
        };
        assert_eq!(
            DegradedMode::derive(&status),
            DegradedMode {
                degraded: false,
                reason: None,
                last_error: None,
                access_denied: false
            }
        );
    }

    #[test]
    fn degraded_while_connecting_with_no_error() {
        let info = DegradedMode::derive(&ConnectionStatus::Connecting { attempt: 1 });
        assert!(info.degraded);
        assert_eq!(info.reason, Some(DegradedReason::Connecting));
        assert_eq!(info.last_error, None);
    }

    #[test]
    fn degraded_when_disconnected_surfaces_last_error() {
        let info = DegradedMode::derive(&ConnectionStatus::Disconnected {
            last_error: Some("connection closed".into()),
            access_denied: false,
            retry_in_ms: 1000,
        });
        assert!(info.degraded);
        assert_eq!(info.reason, Some(DegradedReason::Disconnected));
        assert_eq!(info.last_error.as_deref(), Some("connection closed"));
    }

    #[test]
    fn degraded_when_disconnected_without_prior_error() {
        let info = DegradedMode::derive(&ConnectionStatus::Disconnected {
            last_error: None,
            access_denied: false,
            retry_in_ms: 500,
        });
        assert!(info.degraded);
        assert_eq!(info.last_error, None);
    }

    #[test]
    fn the_banner_reason_is_plain_text_without_os_codes() {
        let raw =
            "transport error: The system cannot find the file specified. (os error -2147024894)";
        assert_eq!(
            plain_reason(raw),
            "The service is not running or is not installed."
        );
        assert_eq!(
            plain_reason("connection to the agent closed"),
            "The connection to the service was lost."
        );
        assert_eq!(
            plain_reason("timed out waiting for the agent"),
            "The service did not answer in time."
        );
        assert!(!plain_reason("protocol violation: x").contains("violation"));
    }

    #[test]
    fn guidance_splits_prose_and_commands_per_os() {
        let windows = Platform::Windows.agent_install_guidance();
        assert!(windows.prose.contains("Arcane Uplink Agent"));
        assert_eq!(windows.commands, ["Start-Service ArcaneUplinkAgent"]);
        let linux = Platform::Linux.agent_install_guidance();
        assert_eq!(
            linux.commands,
            ["sudo systemctl enable --now arcane-uplink-agent"]
        );
        for guidance in [windows, linux] {
            assert!(!guidance.prose.contains('`'));
        }
        let unknown = Platform::Unknown.agent_install_guidance();
        assert!(!unknown.prose.is_empty());
        assert!(unknown.commands.is_empty());
    }

    #[test]
    fn one_block_is_built_per_command_of_each_kind() {
        let blocks = GuidanceBlocks::for_platform(Platform::Linux);
        assert_eq!(blocks.blocks.len(), 3);
        assert_eq!(
            blocks.blocks[0].command(),
            "sudo systemctl enable --now arcane-uplink-agent"
        );
        assert_eq!(
            blocks.blocks[1].command(),
            "sudo usermod -aG arcane-uplink $USER"
        );
        assert_eq!(blocks.blocks[2].command(), "sg arcane-uplink -c uplink-ui");
        assert_eq!(blocks.first_block(GuidanceKind::NotRunning), 0);
        assert_eq!(blocks.first_block(GuidanceKind::NoAccess), 1);
        assert!(GuidanceBlocks::for_platform(Platform::MacOs)
            .blocks
            .is_empty());
    }

    #[test]
    fn no_access_guidance_names_the_group_and_orders_the_commands() {
        let linux = Platform::Linux.agent_access_guidance();
        assert!(linux.prose.contains("arcane-uplink group"));
        assert_eq!(
            linux.commands,
            [
                "sudo usermod -aG arcane-uplink $USER",
                "sg arcane-uplink -c uplink-ui"
            ]
        );
        assert!(Platform::Windows
            .agent_access_guidance()
            .commands
            .is_empty());
    }

    #[test]
    fn access_denied_picks_the_no_access_guidance() {
        let denied = DegradedMode::derive(&ConnectionStatus::Disconnected {
            last_error: Some("transport error: Permission denied (os error 13)".into()),
            access_denied: true,
            retry_in_ms: 500,
        });
        assert!(denied.access_denied);
        assert_eq!(denied.guidance_kind(), GuidanceKind::NoAccess);
        let refused = DegradedMode::derive(&ConnectionStatus::Disconnected {
            last_error: Some("transport error: Connection refused (os error 111)".into()),
            access_denied: false,
            retry_in_ms: 500,
        });
        assert_eq!(refused.guidance_kind(), GuidanceKind::NotRunning);
    }

    fn refused(problem: EndpointProblem) -> DegradedMode {
        let error = uplink_proto::client::ClientError::from(
            problem.into_error("refusing agent socket served by uid 1001"),
        );
        DegradedMode::derive(&ConnectionStatus::Disconnected {
            last_error: Some(error.to_string()),
            access_denied: error.is_access_denied(),
            retry_in_ms: 500,
        })
    }

    #[test]
    fn a_refused_service_is_not_called_stopped_or_missing() {
        for problem in [
            EndpointProblem::Untrusted,
            EndpointProblem::UnsupportedFlatpak,
        ] {
            let info = refused(problem);
            assert_eq!(info.guidance_kind(), GuidanceKind::Problem(problem));
            let text = banner_text(&info, false, Platform::Linux).unwrap();
            let guidance = Platform::Linux.guidance(info.guidance_kind());
            for shown in [text.headline, text.detail, guidance.prose] {
                assert!(!shown.contains("not running"), "{shown}");
                assert!(!shown.contains("not installed"), "{shown}");
            }
            assert!(text.fixable);
            assert!(guidance.commands.is_empty());
        }
    }

    #[test]
    fn an_unsupported_flatpak_names_the_other_packages() {
        let info = refused(EndpointProblem::UnsupportedFlatpak);
        let text = banner_text(&info, false, Platform::Linux).unwrap();
        assert_eq!(text.headline, "This Flatpak setup is not supported");
        let guidance = Platform::Linux.guidance(info.guidance_kind());
        for package in ["deb", "rpm", "AppImage"] {
            assert!(text.detail.contains(package), "{package}");
            assert!(guidance.prose.contains(package), "{package}");
        }
    }

    #[test]
    fn a_folder_missing_from_the_sandbox_asks_for_an_app_restart() {
        const STEPS: &str = "Install or start the service, then restart the app.";
        let info = refused(EndpointProblem::FlatpakFolderMissing);
        assert_eq!(
            banner_text(&info, false, Platform::Linux).unwrap().detail,
            STEPS
        );
        let blocks = GuidanceBlocks::for_platform(Platform::Linux);
        let kind = info.guidance_kind();
        let guidance = blocks.guidance(kind);
        assert!(guidance.prose.starts_with(STEPS));
        assert_eq!(
            blocks.blocks[blocks.first_block(kind)].command(),
            guidance.commands[0]
        );
        // Outside Flatpak the same OS error keeps the plain wording.
        let stopped = DegradedMode::derive(&ConnectionStatus::Disconnected {
            last_error: Some("transport error: No such file or directory (os error 2)".into()),
            access_denied: false,
            retry_in_ms: 500,
        });
        assert_eq!(stopped.guidance_kind(), GuidanceKind::NotRunning);
    }

    #[test]
    fn guidance_has_no_repo_paths_or_jargon() {
        for platform in [
            Platform::Windows,
            Platform::Linux,
            Platform::MacOs,
            Platform::Unknown,
        ] {
            for guidance in [
                platform.agent_install_guidance(),
                platform.agent_access_guidance(),
                platform.guidance(GuidanceKind::Problem(EndpointProblem::Untrusted)),
                platform.guidance(GuidanceKind::Problem(EndpointProblem::UnsupportedFlatpak)),
                platform.guidance(GuidanceKind::Problem(EndpointProblem::FlatpakFolderMissing)),
            ] {
                let text =
                    format!("{} {}", guidance.prose, guidance.commands.join(" ")).to_lowercase();
                for word in ["polkit", "crates/", "unprivileged", "degraded"] {
                    assert!(!text.contains(word), "{word}");
                }
            }
        }
    }

    fn version_mismatch(server_supported: Vec<u16>) -> DegradedMode {
        use uplink_proto::client::ClientError;
        use uplink_proto::handshake::{HandshakeError, HandshakeRejection};
        let error = ClientError::from(HandshakeError::Rejected {
            reason: HandshakeRejection::VersionMismatch,
            server_supported,
        });
        DegradedMode::derive(&ConnectionStatus::Disconnected {
            last_error: Some(error.to_string()),
            access_denied: false,
            retry_in_ms: 500,
        })
    }

    #[test]
    fn a_service_two_versions_behind_is_named_as_the_half_to_update() {
        let info = version_mismatch(vec![uplink_proto::handshake::PROTOCOL_VERSION - 2]);
        assert_eq!(
            info.guidance_kind(),
            GuidanceKind::Outdated(OutdatedSide::Service)
        );
        let text = banner_text(&info, false, Platform::Linux).unwrap();
        assert_eq!(text.headline, "The Arcane Uplink service needs an update");
        assert!(text.detail.contains("Install the latest Arcane Uplink"));
        assert!(text.fixable);
        let guidance = Platform::Windows.guidance(info.guidance_kind());
        assert!(guidance
            .prose
            .starts_with("The Arcane Uplink service is older"));
        assert!(guidance.commands.is_empty());
    }

    #[test]
    fn a_service_newer_than_this_app_names_the_app() {
        let info = version_mismatch(vec![uplink_proto::handshake::PROTOCOL_VERSION + 1]);
        assert_eq!(
            info.guidance_kind(),
            GuidanceKind::Outdated(OutdatedSide::App)
        );
        let text = banner_text(&info, false, Platform::Linux).unwrap();
        assert_eq!(text.headline, "This app needs an update");
        assert!(text.detail.contains("Restart the app"));
        let blocks = GuidanceBlocks::for_platform(Platform::Linux);
        assert_eq!(
            blocks.first_block(info.guidance_kind()),
            blocks.blocks.len()
        );
    }

    #[test]
    fn a_previous_version_service_is_not_degraded() {
        let info = DegradedMode::derive(&ConnectionStatus::Connected {
            protocol_version: uplink_proto::handshake::PREVIOUS_PROTOCOL_VERSION,
            agent_version: "0.5.0".into(),
        });
        assert!(!info.degraded);
        assert_eq!(info.outdated(), None);
        assert!(banner_text(&info, false, Platform::Linux).is_none());
    }

    #[test]
    fn the_banner_reports_an_expected_restart_without_guidance() {
        let gone = DegradedMode::derive(&ConnectionStatus::Disconnected {
            last_error: Some("connection closed".into()),
            access_denied: false,
            retry_in_ms: 500,
        });
        let restarting = banner_text(&gone, true, Platform::Linux).unwrap();
        assert!(restarting.headline.starts_with("Restarting"));
        assert_eq!(restarting.tone, Tone::Info);
        assert!(!restarting.fixable);

        let failed = banner_text(&gone, false, Platform::Linux).unwrap();
        assert_eq!(failed.tone, Tone::Warning);
        assert!(failed.fixable);
        assert!(banner_text(
            &DegradedMode::derive(&ConnectionStatus::Connected {
                protocol_version: 1,
                agent_version: "0.1.0".into(),
            }),
            true,
            Platform::Linux
        )
        .is_none());
    }

    #[test]
    fn a_flatpak_is_never_told_to_start_it_through_sg_or_to_update_itself_for_the_service() {
        let access = Platform::Flatpak.agent_access_guidance();
        assert_eq!(access.commands, ["sudo usermod -aG arcane-uplink $USER"]);
        assert!(access.prose.contains("log out and back in"));
        let blocks = GuidanceBlocks::for_platform(Platform::Flatpak);
        assert_eq!(blocks.blocks.len(), 2);
        assert_eq!(
            blocks.blocks[blocks.first_block(GuidanceKind::NoAccess)].command(),
            access.commands[0]
        );
        assert!(Platform::Flatpak
            .agent_install_guidance()
            .prose
            .contains("deb or rpm"));

        let info = version_mismatch(vec![uplink_proto::handshake::PROTOCOL_VERSION - 2]);
        let kind = info.guidance_kind();
        for shown in [
            blocks.guidance(kind).prose,
            banner_text(&info, false, Platform::Flatpak).unwrap().detail,
        ] {
            assert!(shown.contains("deb or rpm"), "{shown}");
            assert!(!shown.contains("updates the service too"), "{shown}");
        }
    }

    #[test]
    fn a_flatpak_older_than_the_service_is_told_to_install_the_new_flatpak() {
        let info = version_mismatch(vec![uplink_proto::handshake::PROTOCOL_VERSION + 1]);
        let detail = banner_text(&info, false, Platform::Flatpak).unwrap().detail;
        let steps = Platform::Flatpak.guidance(info.guidance_kind()).prose;
        for text in [detail, steps] {
            assert!(text.contains("latest Arcane Uplink Flatpak"), "{text}");
            assert!(!text.contains("Restart the app"), "{text}");
        }
    }

    #[test]
    fn a_flatpak_never_promises_limited_data() {
        let disconnected = |error: &str, access_denied| {
            DegradedMode::derive(&ConnectionStatus::Disconnected {
                last_error: Some(error.into()),
                access_denied,
                retry_in_ms: 500,
            })
        };
        let states = [
            DegradedMode::derive(&ConnectionStatus::Connecting { attempt: 1 }),
            disconnected("transport error", false),
            disconnected("transport error", true),
            version_mismatch(vec![0]),
            version_mismatch(vec![u16::MAX]),
            refused(EndpointProblem::Untrusted),
            refused(EndpointProblem::UnsupportedFlatpak),
            refused(EndpointProblem::FlatpakFolderMissing),
        ];
        let limited = |text: &str| text.contains("imited") || text.contains("basic data");
        for info in states {
            let banner = banner_text(&info, false, Platform::Flatpak).expect("banner");
            assert!(!limited(banner.detail), "{}", banner.detail);
            assert!(!limited(banner.badge), "{}", banner.badge);
        }
        for kind in [
            GuidanceKind::NotRunning,
            GuidanceKind::NoAccess,
            GuidanceKind::Outdated(OutdatedSide::App),
        ] {
            assert!(!limited(guidance_summary(kind, Platform::Flatpak)));
            assert!(limited(guidance_summary(kind, Platform::Linux)));
        }
        let stopped = disconnected("transport error", false);
        assert!(banner_text(&stopped, false, Platform::Flatpak)
            .is_some_and(|b| b.detail.contains("needs the Arcane Uplink service")));
        assert!(banner_text(&stopped, false, Platform::Linux)
            .is_some_and(|b| b.badge == "Limited mode"));
    }
}
