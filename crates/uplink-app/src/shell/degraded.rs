//! Degraded-mode derivation and the banner shown above every route while no agent is connected.

use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Background, Border, Element, Length, Theme};
use uplink_proto::client::ConnectionStatus;

use super::Message;
use crate::features::Route;
use crate::kit::badge::{Badge, Tone};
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

    /// OS-specific "install and start the agent" guidance.
    pub fn agent_install_guidance(self) -> &'static str {
        match self {
            Self::Windows => {
                "Install Arcane Uplink's agent as a Windows service (see the installer or run \
                 the agent's service-install command), then start the 'Arcane Uplink Agent' \
                 service from services.msc or `Start-Service`."
            }
            Self::Linux => {
                "Install the agent's systemd unit and polkit policy (see \
                 crates/uplink-agent/dist/linux), then run \
                 `sudo systemctl enable --now arcane-uplink-agent`."
            }
            Self::MacOs => {
                "Install and start the Arcane Uplink agent for your platform, then reopen this \
                 app."
            }
            Self::Unknown => "Install and start the Arcane Uplink agent, then reopen this app.",
        }
    }
}

/// `None` while connected.
pub fn banner<'a>(
    info: &DegradedMode,
    platform: Platform,
    p: Palette,
) -> Option<Element<'a, Message>> {
    let reason = info.reason?;
    let connecting = reason == DegradedReason::Connecting;
    let tone = if connecting {
        Tone::Info
    } else {
        Tone::Warning
    };
    let headline = if connecting {
        "Connecting to the Arcane Uplink agent..."
    } else {
        "Agent not connected"
    };
    let detail = if connecting {
        "Showing unprivileged data only until the connection is established.".to_owned()
    } else {
        format!(
            "Showing unprivileged, best-effort data only. {}",
            platform.agent_install_guidance()
        )
    };

    let mut body = column![
        text(headline).size(14).color(p.text),
        text(detail).size(12).color(p.text_secondary),
    ]
    .spacing(2)
    .width(Length::Fill);
    if let Some(error) = &info.last_error {
        body = body.push(
            text(format!("Last error: {error}"))
                .size(12)
                .color(p.text_muted),
        );
    }

    let badge = Badge::new(if connecting {
        "Connecting"
    } else {
        "Degraded mode"
    })
    .tone(tone)
    .view(p);
    let mut content = row![badge, body].spacing(12).align_y(Alignment::Center);
    if !connecting {
        content = content.push(
            button(text("Agent setup guidance").size(12))
                .padding([4, 10])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::Navigate(Route::Settings)),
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
    fn guidance_is_platform_specific_with_generic_fallback() {
        assert!(Platform::Windows
            .agent_install_guidance()
            .to_lowercase()
            .contains("service"));
        assert!(Platform::Linux
            .agent_install_guidance()
            .contains("systemctl"));
        assert!(Platform::Unknown
            .agent_install_guidance()
            .to_lowercase()
            .contains("install"));
    }
}
