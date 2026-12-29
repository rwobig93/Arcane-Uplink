//! Channel kind vocabulary and the write-only field handling of the channel form.

use std::fmt;

use uplink_proto::alerts::{ChannelConfig, ChannelKind, SmtpTls};

use super::rule_kinds::Choice;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKindTag {
    DesktopToast,
    Webhook,
    Discord,
    Slack,
    Ntfy,
    Gotify,
    Smtp,
}

impl ChannelKindTag {
    pub const ALL: &'static [ChannelKindTag] = &[
        ChannelKindTag::DesktopToast,
        ChannelKindTag::Webhook,
        ChannelKindTag::Discord,
        ChannelKindTag::Slack,
        ChannelKindTag::Ntfy,
        ChannelKindTag::Gotify,
        ChannelKindTag::Smtp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ChannelKindTag::DesktopToast => "Desktop notification",
            ChannelKindTag::Webhook => "Webhook",
            ChannelKindTag::Discord => "Discord",
            ChannelKindTag::Slack => "Slack",
            ChannelKindTag::Ntfy => "ntfy",
            ChannelKindTag::Gotify => "Gotify",
            ChannelKindTag::Smtp => "Email",
        }
    }

    pub fn of(kind: &ChannelKind) -> Self {
        match kind {
            ChannelKind::DesktopToast => ChannelKindTag::DesktopToast,
            ChannelKind::Webhook => ChannelKindTag::Webhook,
            ChannelKind::Discord => ChannelKindTag::Discord,
            ChannelKind::Slack => ChannelKindTag::Slack,
            ChannelKind::Ntfy { .. } => ChannelKindTag::Ntfy,
            ChannelKind::Gotify { .. } => ChannelKindTag::Gotify,
            ChannelKind::Smtp { .. } => ChannelKindTag::Smtp,
        }
    }

    /// Every kind but the desktop notification carries a write-only credential set through
    /// `SetChannelSecret`.
    pub fn has_secret(self) -> bool {
        self != ChannelKindTag::DesktopToast
    }

    pub fn secret_label(self) -> &'static str {
        match self {
            ChannelKindTag::Webhook => "Webhook address",
            ChannelKindTag::Discord => "Discord webhook address",
            ChannelKindTag::Slack => "Slack webhook address",
            ChannelKindTag::Ntfy => "Access token (optional)",
            ChannelKindTag::Gotify => "Access token",
            ChannelKindTag::Smtp => "Password",
            ChannelKindTag::DesktopToast => "Credentials",
        }
    }

    /// What the stored credential is called in sentences and button text.
    pub fn secret_noun(self) -> &'static str {
        match self {
            ChannelKindTag::Webhook | ChannelKindTag::Discord | ChannelKindTag::Slack => {
                "webhook address"
            }
            ChannelKindTag::Ntfy | ChannelKindTag::Gotify => "access token",
            ChannelKindTag::Smtp => "password",
            ChannelKindTag::DesktopToast => "credentials",
        }
    }

    /// A fresh default payload, used when a new channel's kind selector switches.
    pub fn default_kind(self) -> ChannelKind {
        match self {
            ChannelKindTag::DesktopToast => ChannelKind::DesktopToast,
            ChannelKindTag::Webhook => ChannelKind::Webhook,
            ChannelKindTag::Discord => ChannelKind::Discord,
            ChannelKindTag::Slack => ChannelKind::Slack,
            ChannelKindTag::Ntfy => ChannelKind::Ntfy {
                server_url: String::new(),
                server_url_set: false,
                topic: String::new(),
                topic_set: false,
            },
            ChannelKindTag::Gotify => ChannelKind::Gotify {
                server_url: String::new(),
                server_url_set: false,
            },
            ChannelKindTag::Smtp => ChannelKind::Smtp {
                host: String::new(),
                port: 587,
                tls: SmtpTls::StartTls,
                username: None,
                username_set: false,
                from: String::new(),
                to: Vec::new(),
                allow_private_networks: false,
            },
        }
    }
}

impl fmt::Display for ChannelKindTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

pub const SMTP_TLS_OPTIONS: &[Choice<SmtpTls>] = &[
    Choice::new(SmtpTls::None, "None"),
    Choice::new(SmtpTls::StartTls, "STARTTLS (upgrades after connecting)"),
    Choice::new(SmtpTls::Implicit, "SSL/TLS (encrypted from the start)"),
];

/// What may be shown of each value the agent withheld at Read tier, or `None` when nothing is
/// stored for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredChannelFields {
    pub server_url: Option<String>,
    pub topic: Option<String>,
    pub username: Option<String>,
}

/// Reads the `*_set` flags of a channel's Read-tier form. A server URL shows its origin; a
/// topic or username shows nothing but "set".
pub fn stored_channel_fields(kind: Option<&ChannelKind>) -> StoredChannelFields {
    match kind {
        Some(ChannelKind::Ntfy {
            server_url,
            server_url_set,
            topic_set,
            ..
        }) => StoredChannelFields {
            server_url: server_url_set.then(|| server_url.clone()),
            topic: topic_set.then(String::new),
            username: None,
        },
        Some(ChannelKind::Gotify {
            server_url,
            server_url_set,
        }) => StoredChannelFields {
            server_url: server_url_set.then(|| server_url.clone()),
            ..StoredChannelFields::default()
        },
        Some(ChannelKind::Smtp {
            username_set: true, ..
        }) => StoredChannelFields {
            username: Some(String::new()),
            ..StoredChannelFields::default()
        },
        _ => StoredChannelFields::default(),
    }
}

/// The form's starting state for a channel: every value kept by its `*_set` flag is blanked,
/// so the redacted display text is never sent back on save.
pub fn channel_for_edit(config: &ChannelConfig) -> ChannelConfig {
    let kind = match &config.kind {
        ChannelKind::Ntfy {
            server_url,
            server_url_set,
            topic,
            topic_set,
        } => ChannelKind::Ntfy {
            server_url: if *server_url_set {
                String::new()
            } else {
                server_url.clone()
            },
            server_url_set: *server_url_set,
            topic: if *topic_set {
                String::new()
            } else {
                topic.clone()
            },
            topic_set: *topic_set,
        },
        ChannelKind::Gotify {
            server_url,
            server_url_set,
        } => ChannelKind::Gotify {
            server_url: if *server_url_set {
                String::new()
            } else {
                server_url.clone()
            },
            server_url_set: *server_url_set,
        },
        ChannelKind::Smtp {
            host,
            port,
            tls,
            username,
            username_set,
            from,
            to,
            allow_private_networks,
        } => ChannelKind::Smtp {
            host: host.clone(),
            port: *port,
            tls: *tls,
            username: if *username_set {
                None
            } else {
                username.clone()
            },
            username_set: *username_set,
            from: from.clone(),
            to: to.clone(),
            allow_private_networks: *allow_private_networks,
        },
        other => other.clone(),
    };
    ChannelConfig {
        kind,
        ..config.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ntfy_read_form() -> ChannelConfig {
        ChannelConfig {
            id: "push".into(),
            name: "Push".into(),
            enabled: true,
            kind: ChannelKind::Ntfy {
                server_url: "https://ntfy.example.com".into(),
                server_url_set: true,
                topic: String::new(),
                topic_set: true,
            },
        }
    }

    #[test]
    fn stored_values_show_only_what_the_agent_allows() {
        let config = ntfy_read_form();
        let stored = stored_channel_fields(Some(&config.kind));
        assert_eq!(
            stored.server_url.as_deref(),
            Some("https://ntfy.example.com")
        );
        assert_eq!(stored.topic.as_deref(), Some(""));
        assert_eq!(stored.username, None);
        assert_eq!(stored_channel_fields(None), StoredChannelFields::default());
    }

    #[test]
    fn editing_blanks_every_value_the_flags_keep() {
        let edited = channel_for_edit(&ntfy_read_form());
        assert_eq!(
            edited.kind,
            ChannelKind::Ntfy {
                server_url: String::new(),
                server_url_set: true,
                topic: String::new(),
                topic_set: true,
            }
        );
    }

    #[test]
    fn values_without_a_flag_are_left_alone_when_editing() {
        let config = ChannelConfig {
            id: "g".into(),
            name: "G".into(),
            enabled: true,
            kind: ChannelKind::Gotify {
                server_url: "https://gotify.example.com".into(),
                server_url_set: false,
            },
        };
        assert_eq!(channel_for_edit(&config), config);
    }

    #[test]
    fn a_kept_smtp_username_is_cleared_for_editing() {
        let config = ChannelConfig {
            id: "m".into(),
            name: "Mail".into(),
            enabled: true,
            kind: ChannelKind::Smtp {
                host: "smtp.example.com".into(),
                port: 587,
                tls: SmtpTls::StartTls,
                username: Some("redacted".into()),
                username_set: true,
                from: "a@example.com".into(),
                to: vec!["b@example.com".into()],
                allow_private_networks: false,
            },
        };
        let ChannelKind::Smtp {
            username,
            username_set,
            ..
        } = channel_for_edit(&config).kind
        else {
            panic!("kind changed");
        };
        assert_eq!(username, None);
        assert!(username_set);
    }

    #[test]
    fn credentials_are_named_plainly_and_never_secret() {
        for tag in ChannelKindTag::ALL {
            assert!(!tag.secret_noun().contains("secret"));
            assert!(!tag.secret_label().to_lowercase().contains("secret"));
            assert!(!tag.label().contains("toast") && !tag.label().contains("SMTP"));
        }
        assert_eq!(ChannelKindTag::Smtp.secret_noun(), "password");
        assert_eq!(ChannelKindTag::Ntfy.secret_noun(), "access token");
    }

    #[test]
    fn only_the_desktop_toast_has_no_secret() {
        for tag in ChannelKindTag::ALL {
            assert_eq!(tag.has_secret(), *tag != ChannelKindTag::DesktopToast);
            assert_eq!(ChannelKindTag::of(&tag.default_kind()), *tag);
        }
    }
}
