//! Channel editor: form state, edits and rendering.
//!
//! Secrets and the fields the agent withholds at Read tier (ntfy topic, server URLs, SMTP
//! username) are write-only. They start blank, are never filled from what the agent returned,
//! and are only sent when the user deliberately replaces them; an untouched field is kept by its
//! `*_set` flag on save. A secret travels as its own command: right after a new channel is created,
//! or through its own save action for an existing one. A mail password or access token belongs to
//! the server (for mail also the account) it was entered for, so after changing those it is typed
//! again and saved with the channel.

/// Shown when the mail server port is outside 1-65535.
pub const PORT_INVALID: &str = "Port must be a number from 1 to 65535.";

use uplink_proto::alerts::{
    ChannelConfig, ChannelKind, ChannelView, ConfigureCommand, Secret, SmtpTls,
};

use super::channel_kinds::{
    channel_for_edit, stored_channel_fields, ChannelKindTag, StoredChannelFields,
};
use super::client::Failure;
use super::format::new_id;
use crate::kit::form_draft::FormDraft;

#[derive(Debug, Clone, PartialEq)]
pub enum ChannelEdit {
    Name(String),
    Enabled(bool),
    Kind(ChannelKindTag),
    NtfyServer(String),
    NtfyServerKept(bool),
    NtfyTopic(String),
    NtfyTopicKept(bool),
    GotifyServer(String),
    GotifyServerKept(bool),
    SmtpHost(String),
    SmtpPort(String),
    SmtpTls(SmtpTls),
    SmtpUsername(String),
    SmtpUsernameKept(bool),
    SmtpFrom(String),
    SmtpTo(String),
    SmtpLocalNetwork(bool),
    SecretInput(String),
    ReplaceSecret(bool),
}

#[derive(Debug, Clone)]
pub struct ChannelForm {
    channel: FormDraft<ChannelConfig, Failure>,
    stored: StoredChannelFields,
    /// Why the service refuses to send through the stored channel.
    problem: Option<String>,
    secret_set: bool,
    is_new: bool,
    /// The configuration the service holds, as this form would send it.
    saved_kind: ChannelKind,
    port_text: String,
    username_text: String,
    to_text: String,
    secret_input: String,
    replacing_secret: bool,
    pub secret_saving: bool,
    /// The create step succeeded and the typed secret is being stored; the dialog closes once it
    /// is.
    pub completing_create: bool,
    pub testing: bool,
    pub secret_error: Option<Failure>,
    /// The next channel list should refresh the stored-field display from the agent.
    pub refresh_pending: bool,
}

impl ChannelForm {
    pub fn blank() -> Self {
        let channel = ChannelConfig {
            id: new_id("channel"),
            name: String::new(),
            enabled: true,
            kind: ChannelKindTag::DesktopToast.default_kind(),
        };
        Self::seed(channel, StoredChannelFields::default(), false, true)
    }

    /// A form for an existing channel as returned at Read tier.
    pub fn edit(view: &ChannelView) -> Self {
        Self {
            problem: view.problem.clone(),
            ..Self::seed(
                channel_for_edit(&view.config),
                stored_channel_fields(Some(&view.config.kind)),
                view.secret_set,
                false,
            )
        }
    }

    fn seed(
        channel: ChannelConfig,
        stored: StoredChannelFields,
        secret_set: bool,
        is_new: bool,
    ) -> Self {
        let (port_text, username_text, to_text) = match &channel.kind {
            ChannelKind::Smtp {
                port, username, to, ..
            } => (
                port.to_string(),
                username.clone().unwrap_or_default(),
                to.join(", "),
            ),
            _ => ("587".to_owned(), String::new(), String::new()),
        };
        let mut form = Self {
            saved_kind: channel.kind.clone(),
            channel: FormDraft::new(channel),
            stored,
            problem: None,
            secret_set,
            is_new,
            port_text,
            username_text,
            to_text,
            secret_input: String::new(),
            replacing_secret: is_new,
            secret_saving: false,
            completing_create: false,
            testing: false,
            secret_error: None,
            refresh_pending: false,
        };
        form.saved_kind = form.to_config().kind;
        form
    }

    pub fn is_new(&self) -> bool {
        self.is_new
    }

    pub fn id(&self) -> &str {
        &self.channel.draft().id
    }

    pub fn tag(&self) -> ChannelKindTag {
        ChannelKindTag::of(&self.channel.draft().kind)
    }

    pub fn is_saving(&self) -> bool {
        self.channel.is_saving()
    }

    pub fn error(&self) -> Option<&Failure> {
        self.channel.error()
    }

    /// Marks the save as in flight and returns the configuration to send.
    pub fn begin_save(&mut self) -> ChannelConfig {
        self.channel.begin_save();
        self.to_config()
    }

    /// Ends the in-flight save: a stored channel becomes the new baseline, a failure is kept to
    /// show.
    pub fn finish_save(&mut self, result: Result<(), Failure>) {
        match result {
            Ok(()) => {
                self.saved_kind = self.to_config().kind;
                self.channel.on_saved(self.channel.draft().clone());
            }
            Err(failure) => self.channel.on_failed(failure),
        }
    }

    /// The channel is now stored on the agent as edited, so its secret can be set and it can be
    /// tested.
    pub fn mark_created(&mut self) {
        self.is_new = false;
        self.refresh_pending = true;
        self.replacing_secret = true;
    }

    /// Takes the stored-field display and secret flag from the agent's current view.
    pub fn refresh_from(&mut self, view: &ChannelView) {
        self.stored = stored_channel_fields(Some(&view.config.kind));
        self.secret_set = view.secret_set;
        self.problem = view.problem.clone();
        self.refresh_pending = false;
    }

    pub fn secret_stored(&self) -> bool {
        self.secret_set
    }

    /// Whether the unsaved edits leave the saved password or access token behind: the service
    /// removes it when they are saved.
    pub fn secret_outdated(&self) -> bool {
        // A kept server address is blank here; its origin is what the service showed.
        let mut saved = self.saved_kind.clone();
        if let ChannelKind::Ntfy {
            server_url,
            server_url_set: true,
            ..
        }
        | ChannelKind::Gotify {
            server_url,
            server_url_set: true,
        } = &mut saved
        {
            *server_url = self.stored.server_url.clone().unwrap_or_default();
        }
        !self.is_new && !self.to_config().kind.keeps_secret(&saved)
    }

    pub fn port_is_valid(&self) -> bool {
        self.port_text
            .trim()
            .parse::<u16>()
            .is_ok_and(|port| port != 0)
    }

    /// Whether a new channel of this kind is unusable without its secret: the secret is the
    /// destination address.
    fn secret_required(&self) -> bool {
        self.is_new
            && matches!(
                self.tag(),
                ChannelKindTag::Webhook | ChannelKindTag::Discord | ChannelKindTag::Slack
            )
    }

    pub fn can_save(&self) -> bool {
        !self.is_saving()
            && !self.secret_saving
            && (self.tag() != ChannelKindTag::Smtp || self.port_is_valid())
            && (!self.secret_required() || !self.secret_input.is_empty())
    }

    /// The configuration to save. Fields kept by their `*_set` flag carry no value; the agent
    /// keeps what it holds.
    pub fn to_config(&self) -> ChannelConfig {
        let mut config = self.channel.draft().clone();
        if let ChannelKind::Smtp {
            port,
            username,
            username_set,
            to,
            ..
        } = &mut config.kind
        {
            if let Some(parsed) = self
                .port_text
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
            {
                *port = parsed;
            }
            *username = if *username_set {
                None
            } else {
                Some(self.username_text.trim().to_owned()).filter(|name| !name.is_empty())
            };
            *to = self
                .to_text
                .split(',')
                .map(str::trim)
                .filter(|address| !address.is_empty())
                .map(str::to_owned)
                .collect();
        }
        config
    }

    /// The command that stores a typed secret; `None` while the user has typed nothing, so an
    /// untouched secret is never sent.
    pub fn secret_command(&self) -> Option<ConfigureCommand> {
        (!self.secret_input.is_empty()).then(|| ConfigureCommand::SetChannelSecret {
            channel_id: self.channel.draft().id.clone(),
            secret: Secret(self.secret_input.clone()),
        })
    }

    /// Drops the typed secret from memory once the attempt to store it has finished.
    pub fn clear_secret_input(&mut self) {
        self.secret_input.clear();
    }

    pub fn secret_input_is_empty(&self) -> bool {
        self.secret_input.is_empty()
    }

    pub fn apply(&mut self, edit: ChannelEdit) {
        match edit {
            ChannelEdit::Name(name) => self.channel.draft_mut().name = name,
            ChannelEdit::Enabled(enabled) => self.channel.draft_mut().enabled = enabled,
            ChannelEdit::Kind(tag) => {
                if self.is_new {
                    self.channel.draft_mut().kind = tag.default_kind();
                    self.port_text = "587".to_owned();
                    self.username_text.clear();
                    self.to_text.clear();
                }
            }
            ChannelEdit::SecretInput(value) => self.secret_input = value,
            ChannelEdit::ReplaceSecret(replacing) => {
                self.replacing_secret = replacing;
                if !replacing {
                    self.secret_input.clear();
                }
            }
            ChannelEdit::SmtpPort(value) => self.port_text = value,
            ChannelEdit::SmtpTo(value) => self.to_text = value,
            ChannelEdit::SmtpUsername(value) => self.username_text = value,
            ChannelEdit::SmtpUsernameKept(kept) => {
                self.username_text.clear();
                if let ChannelKind::Smtp { username_set, .. } = &mut self.channel.draft_mut().kind {
                    *username_set = kept;
                }
            }
            other => self.apply_kind_edit(other),
        }
    }

    fn apply_kind_edit(&mut self, edit: ChannelEdit) {
        match (&mut self.channel.draft_mut().kind, edit) {
            (ChannelKind::Ntfy { server_url, .. }, ChannelEdit::NtfyServer(value)) => {
                *server_url = value;
            }
            (
                ChannelKind::Ntfy {
                    server_url,
                    server_url_set,
                    ..
                },
                ChannelEdit::NtfyServerKept(kept),
            ) => {
                *server_url_set = kept;
                server_url.clear();
            }
            (ChannelKind::Ntfy { topic, .. }, ChannelEdit::NtfyTopic(value)) => *topic = value,
            (
                ChannelKind::Ntfy {
                    topic, topic_set, ..
                },
                ChannelEdit::NtfyTopicKept(kept),
            ) => {
                *topic_set = kept;
                topic.clear();
            }
            (ChannelKind::Gotify { server_url, .. }, ChannelEdit::GotifyServer(value)) => {
                *server_url = value;
            }
            (
                ChannelKind::Gotify {
                    server_url,
                    server_url_set,
                },
                ChannelEdit::GotifyServerKept(kept),
            ) => {
                *server_url_set = kept;
                server_url.clear();
            }
            (ChannelKind::Smtp { host, .. }, ChannelEdit::SmtpHost(value)) => *host = value,
            (ChannelKind::Smtp { tls, .. }, ChannelEdit::SmtpTls(value)) => *tls = value,
            (ChannelKind::Smtp { from, .. }, ChannelEdit::SmtpFrom(value)) => *from = value,
            (
                ChannelKind::Smtp {
                    allow_private_networks,
                    ..
                },
                ChannelEdit::SmtpLocalNetwork(allowed),
            ) => *allow_private_networks = allowed,
            _ => {}
        }
    }
}

mod view;

pub use view::{error_block, inline_failure};

#[cfg(test)]
mod tests;
