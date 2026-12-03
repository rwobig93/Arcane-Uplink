//! Degraded-mode derivation and the banner shown above every route while no agent is connected.

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Background, Border, Color, Element, Length, Task, Theme};
use uplink_proto::client::ConnectionStatus;

use super::ctx::AppCtx;
use super::Message;
use crate::kit::badge::{Badge, Tone};
use crate::kit::command_block::{self, CommandBlock};
use crate::kit::focus_button::focus_button;
use crate::kit::modal::Modal;
use crate::theme::color::with_alpha;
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
}

impl DegradedMode {
    pub fn derive(status: &ConnectionStatus) -> Self {
        match status {
            ConnectionStatus::Connected { .. } => Self {
                degraded: false,
                reason: None,
                last_error: None,
            },
            ConnectionStatus::Connecting { .. } => Self {
                degraded: true,
                reason: Some(DegradedReason::Connecting),
                last_error: None,
            },
            ConnectionStatus::Disconnected { last_error, .. } => Self {
                degraded: true,
                reason: Some(DegradedReason::Disconnected),
                last_error: last_error.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
    MacOs,
    Unknown,
}

impl Platform {
    pub fn current() -> Self {
        match std::env::consts::OS {
            "windows" => Self::Windows,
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
            Self::MacOs | Self::Unknown => Guidance {
                prose: "Install and start the Arcane Uplink service for your system, then \
                        reopen Arcane Uplink.",
                commands: &[],
            },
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

/// Copy-ready command blocks for one [`Guidance`].
#[derive(Debug)]
pub struct GuidanceBlocks {
    guidance: Guidance,
    blocks: Vec<CommandBlock>,
}

impl GuidanceBlocks {
    pub fn new(guidance: Guidance) -> Self {
        Self {
            guidance,
            blocks: guidance
                .commands
                .iter()
                .map(|command| CommandBlock::new(command))
                .collect(),
        }
    }

    pub fn for_platform(platform: Platform) -> Self {
        Self::new(platform.agent_install_guidance())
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

    /// The prose in `prose_color`, then one block per command.
    pub fn view<'a>(&'a self, prose_color: Color, p: Palette) -> Element<'a, GuidanceMessage> {
        let mut body = column![text(self.guidance.prose).size(13).color(prose_color)].spacing(8);
        for (index, block) in self.blocks.iter().enumerate() {
            body = body.push(block.view(p).map(move |message| (index, message)));
        }
        body.into()
    }
}

/// Title of the dialog that explains how to start the service.
pub const GUIDANCE_TITLE: &str = "How to fix this";

/// Dialog over `base` with the steps in `blocks`; `close` is sent when it is dismissed and
/// `on_block` wraps the command block messages.
pub fn guidance_modal<'a>(
    base: Element<'a, Message>,
    blocks: &'a GuidanceBlocks,
    on_block: fn(GuidanceMessage) -> Message,
    close: Message,
    p: Palette,
) -> Element<'a, Message> {
    let body = column![
        text("The Arcane Uplink service is not running, so the app shows limited data.")
            .size(13)
            .color(p.text),
        blocks.view(p.text_secondary, p).map(on_block),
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

/// `None` while connected.
pub fn banner<'a>(info: &DegradedMode, p: Palette) -> Option<Element<'a, Message>> {
    let reason = info.reason?;
    let connecting = reason == DegradedReason::Connecting;
    let tone = if connecting {
        Tone::Info
    } else {
        Tone::Warning
    };
    let headline = if connecting {
        "Connecting to the Arcane Uplink service..."
    } else {
        "Not connected to the Arcane Uplink service"
    };
    let detail = if connecting {
        "Showing limited data until the connection is established."
    } else {
        "Limited mode: only basic data is shown until the service is running."
    };

    let mut body = column![
        text(headline).size(14).color(p.text),
        text(detail).size(12).color(p.text_secondary),
    ]
    .spacing(2)
    .width(Length::Fill);
    if let Some(error) = &info.last_error {
        body = body.push(text(plain_reason(error)).size(12).color(p.text_muted));
    }

    let badge = Badge::new(if connecting {
        "Connecting"
    } else {
        "Limited mode"
    })
    .tone(tone)
    .view(p);
    let mut content = row![badge, body].spacing(12).align_y(Alignment::Center);
    if !connecting {
        content = content.push(
            focus_button(p, text("How to fix this").size(12))
                .padding([4, 10])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::Guidance(true)),
        );
    }

    let accent = tone.color(&p);
    Some(
        container(content)
            .width(Length::Fill)
            .padding([10, 14])
            .style(move |_: &Theme| container::Style {
                background: Some(Background::Color(with_alpha(accent, 0.1))),
                border: Border {
                    color: with_alpha(accent, 0.5),
                    width: 1.0,
                    radius: 8.0.into(),
                },
                ..Default::default()
            })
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
                last_error: None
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
    fn one_block_is_built_per_command() {
        let blocks = GuidanceBlocks::for_platform(Platform::Linux);
        assert_eq!(blocks.blocks.len(), 1);
        assert_eq!(
            blocks.blocks[0].command(),
            "sudo systemctl enable --now arcane-uplink-agent"
        );
        assert!(GuidanceBlocks::for_platform(Platform::MacOs)
            .blocks
            .is_empty());
    }

    #[test]
    fn guidance_has_no_repo_paths_or_jargon() {
        for platform in [
            Platform::Windows,
            Platform::Linux,
            Platform::MacOs,
            Platform::Unknown,
        ] {
            let guidance = platform.agent_install_guidance();
            let text = format!("{} {}", guidance.prose, guidance.commands.join(" ")).to_lowercase();
            for word in ["polkit", "crates/", "unprivileged", "degraded"] {
                assert!(!text.contains(word), "{word}");
            }
        }
    }
}
