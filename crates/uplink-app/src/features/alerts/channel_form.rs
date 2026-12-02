//! Channel editor: form state, edits and rendering.
//!
//! Secrets and the fields the agent withholds at Read tier (ntfy topic, server URLs, SMTP
//! username) are write-only. They start blank, are never filled from what the agent returned,
//! and are only sent when the user deliberately replaces them; an untouched field is kept by its
//! `*_set` flag on save, and a secret travels only through its own "Save secret" action.

use iced::widget::{column, container, pick_list, row, scrollable, text};
use iced::{Alignment, Element, Length};
use uplink_proto::alerts::{
    ChannelConfig, ChannelKind, ChannelView, ConfigureCommand, Secret, SmtpTls,
};

use super::channel_kinds::{
    channel_for_edit, stored_channel_fields, ChannelKindTag, StoredChannelFields, SMTP_TLS_OPTIONS,
};
use super::client::Failure;
use super::format::new_id;
use super::rule_kinds::Choice;
use crate::kit::form::{action_button, error_text, field, input, muted_text, small_button, switch};
use crate::theme::{ButtonKind, Palette};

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
    SecretInput(String),
    ReplaceSecret(bool),
}

#[derive(Debug, Clone)]
pub struct ChannelForm {
    channel: ChannelConfig,
    stored: StoredChannelFields,
    secret_set: bool,
    is_new: bool,
    port_text: String,
    username_text: String,
    to_text: String,
    secret_input: String,
    replacing_secret: bool,
    pub saving: bool,
    pub secret_saving: bool,
    pub testing: bool,
    pub error: Option<Failure>,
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
        Self::seed(
            channel_for_edit(&view.config),
            stored_channel_fields(Some(&view.config.kind)),
            view.secret_set,
            false,
        )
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
        Self {
            channel,
            stored,
            secret_set,
            is_new,
            port_text,
            username_text,
            to_text,
            secret_input: String::new(),
            replacing_secret: is_new,
            saving: false,
            secret_saving: false,
            testing: false,
            error: None,
            secret_error: None,
            refresh_pending: false,
        }
    }

    pub fn is_new(&self) -> bool {
        self.is_new
    }

    pub fn id(&self) -> &str {
        &self.channel.id
    }

    pub fn tag(&self) -> ChannelKindTag {
        ChannelKindTag::of(&self.channel.kind)
    }

    /// The new channel now exists on the agent, so its secret can be set and it can be tested.
    pub fn mark_created(&mut self) {
        self.is_new = false;
        self.refresh_pending = true;
        self.replacing_secret = true;
    }

    /// Takes the stored-field display and secret flag from the agent's current view.
    pub fn refresh_from(&mut self, view: &ChannelView) {
        self.stored = stored_channel_fields(Some(&view.config.kind));
        self.secret_set = view.secret_set;
        self.refresh_pending = false;
    }

    pub fn secret_stored(&self) -> bool {
        self.secret_set
    }

    pub fn port_is_valid(&self) -> bool {
        self.port_text.trim().parse::<u16>().is_ok()
    }

    pub fn can_save(&self) -> bool {
        !self.saving && (self.tag() != ChannelKindTag::Smtp || self.port_is_valid())
    }

    /// The configuration to save. Fields kept by their `*_set` flag carry no value; the agent
    /// keeps what it holds.
    pub fn to_config(&self) -> ChannelConfig {
        let mut config = self.channel.clone();
        if let ChannelKind::Smtp {
            port,
            username,
            username_set,
            to,
            ..
        } = &mut config.kind
        {
            if let Ok(parsed) = self.port_text.trim().parse::<u16>() {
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
            channel_id: self.channel.id.clone(),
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
            ChannelEdit::Name(name) => self.channel.name = name,
            ChannelEdit::Enabled(enabled) => self.channel.enabled = enabled,
            ChannelEdit::Kind(tag) => {
                if self.is_new {
                    self.channel.kind = tag.default_kind();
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
                if let ChannelKind::Smtp { username_set, .. } = &mut self.channel.kind {
                    *username_set = kept;
                }
            }
            other => self.apply_kind_edit(other),
        }
    }

    fn apply_kind_edit(&mut self, edit: ChannelEdit) {
        match (&mut self.channel.kind, edit) {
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
            _ => {}
        }
    }

    pub fn view<'a>(
        &'a self,
        p: Palette,
        wrap: fn(ChannelEdit) -> super::Message,
    ) -> Element<'a, super::Message> {
        let mut body = column![
            field(
                p,
                "Name",
                None,
                input(p, "Channel name", &self.channel.name, move |v| wrap(
                    ChannelEdit::Name(v)
                ))
            ),
            row![
                switch(p, "Enabled", self.channel.enabled, move |v| wrap(
                    ChannelEdit::Enabled(v)
                )),
                self.kind_picker(p, wrap),
            ]
            .spacing(24)
            .align_y(Alignment::Center),
        ]
        .spacing(12);

        body = match &self.channel.kind {
            ChannelKind::Ntfy {
                server_url,
                server_url_set,
                topic,
                topic_set,
            } => body
                .push(write_only_field(
                    p,
                    "Server URL",
                    "server URL",
                    *server_url_set,
                    self.stored.server_url.as_deref(),
                    server_url,
                    move |v| wrap(ChannelEdit::NtfyServer(v)),
                    move |k| wrap(ChannelEdit::NtfyServerKept(k)),
                ))
                .push(write_only_field(
                    p,
                    "Topic",
                    "topic",
                    *topic_set,
                    self.stored.topic.as_deref(),
                    topic,
                    move |v| wrap(ChannelEdit::NtfyTopic(v)),
                    move |k| wrap(ChannelEdit::NtfyTopicKept(k)),
                )),
            ChannelKind::Gotify {
                server_url,
                server_url_set,
            } => body.push(write_only_field(
                p,
                "Server URL",
                "server URL",
                *server_url_set,
                self.stored.server_url.as_deref(),
                server_url,
                move |v| wrap(ChannelEdit::GotifyServer(v)),
                move |k| wrap(ChannelEdit::GotifyServerKept(k)),
            )),
            ChannelKind::Smtp {
                host,
                tls,
                username_set,
                from,
                ..
            } => body
                .push(
                    row![
                        field(
                            p,
                            "Host",
                            None,
                            input(p, "smtp.example.com", host, move |v| wrap(
                                ChannelEdit::SmtpHost(v)
                            ))
                        ),
                        container(field(
                            p,
                            "Port",
                            None,
                            input(p, "587", &self.port_text, move |v| wrap(
                                ChannelEdit::SmtpPort(v)
                            ))
                        ))
                        .width(90),
                        container(field(
                            p,
                            "TLS",
                            None,
                            pick_list(
                                SMTP_TLS_OPTIONS,
                                SMTP_TLS_OPTIONS.iter().copied().find(|c| c.value == *tls),
                                move |c: Choice<SmtpTls>| wrap(ChannelEdit::SmtpTls(c.value)),
                            )
                            .text_size(13)
                            .padding([6, 10])
                            .style(p.pick_list())
                            .menu_style(p.menu())
                        ))
                        .width(150),
                    ]
                    .spacing(12),
                )
                .push(write_only_field(
                    p,
                    "Username (optional)",
                    "username",
                    *username_set,
                    self.stored.username.as_deref(),
                    &self.username_text,
                    move |v| wrap(ChannelEdit::SmtpUsername(v)),
                    move |k| wrap(ChannelEdit::SmtpUsernameKept(k)),
                ))
                .push(field(
                    p,
                    "From address",
                    None,
                    input(p, "uplink@example.com", from, move |v| {
                        wrap(ChannelEdit::SmtpFrom(v))
                    }),
                ))
                .push(field(
                    p,
                    "To addresses (comma-separated)",
                    None,
                    input(p, "me@example.com", &self.to_text, move |v| {
                        wrap(ChannelEdit::SmtpTo(v))
                    }),
                )),
            _ => body,
        };
        if self.tag() == ChannelKindTag::Smtp && !self.port_is_valid() {
            body = body.push(error_text(p, "Port must be a number from 0 to 65535."));
        }
        if self.tag().has_secret() {
            body = body.push(self.secret_section(p, wrap));
        }
        if let Some(error) = &self.error {
            body = body.push(error_block(p, error));
        }
        scrollable(container(body).padding([0, 12]))
            .style(p.scrollable())
            .height(Length::Fixed(430.0))
            .into()
    }

    fn kind_picker<'a>(
        &'a self,
        p: Palette,
        wrap: fn(ChannelEdit) -> super::Message,
    ) -> Element<'a, super::Message> {
        let picker = pick_list(
            ChannelKindTag::ALL,
            Some(self.tag()),
            move |tag: ChannelKindTag| wrap(ChannelEdit::Kind(tag)),
        )
        .text_size(13)
        .padding([6, 10])
        .style(p.pick_list())
        .menu_style(p.menu());
        if self.is_new {
            field(p, "Type", None, picker)
        } else {
            field(
                p,
                "Type",
                None,
                text(self.tag().label()).size(13).color(p.text),
            )
        }
    }

    fn secret_section<'a>(
        &'a self,
        p: Palette,
        wrap: fn(ChannelEdit) -> super::Message,
    ) -> Element<'a, super::Message> {
        let label = self.tag().secret_label();
        let control: Element<'a, super::Message> = if self.is_new {
            muted_text(p, "Save the channel first, then set its secret.")
        } else if !self.replacing_secret {
            row![
                text(if self.secret_set {
                    "Secret: set"
                } else {
                    "Secret: not set"
                })
                .size(13)
                .color(p.text),
                small_button(
                    p,
                    "Replace",
                    ButtonKind::Ghost,
                    Some(wrap(ChannelEdit::ReplaceSecret(true)))
                ),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .into()
        } else {
            let save_label = if self.secret_saving {
                "Saving..."
            } else {
                "Save secret"
            };
            let can_save = !self.secret_saving && !self.secret_input_is_empty();
            let mut line = row![
                input(p, label, &self.secret_input, move |v| wrap(
                    ChannelEdit::SecretInput(v)
                ))
                .secure(true),
                small_button(
                    p,
                    save_label,
                    ButtonKind::Primary,
                    can_save.then_some(super::Message::SaveChannelSecret)
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if self.secret_set {
                line = line.push(small_button(
                    p,
                    "Cancel",
                    ButtonKind::Ghost,
                    Some(wrap(ChannelEdit::ReplaceSecret(false))),
                ));
            }
            let mut stack = column![line].spacing(4);
            if let Some(error) = &self.secret_error {
                stack = stack.push(error_text(p, error.message().to_owned()));
            }
            stack.into()
        };
        field(p, label, None, control)
    }

    /// Footer actions for the modal.
    pub fn footer<'a>(&'a self, p: Palette) -> Element<'a, super::Message> {
        let save_label = if self.saving {
            "Saving..."
        } else {
            "Save channel"
        };
        let mut actions = row![].spacing(8).align_y(Alignment::Center);
        if !self.is_new {
            let test_label = if self.testing {
                "Sending test..."
            } else {
                "Send test"
            };
            actions = actions.push(action_button(
                p,
                test_label,
                ButtonKind::Ghost,
                (!self.testing).then_some(super::Message::TestChannel),
            ));
        }
        actions = actions
            .push(crate::kit::form::spacer())
            .push(action_button(
                p,
                "Cancel",
                ButtonKind::Ghost,
                Some(super::Message::CloseChannelForm),
            ))
            .push(action_button(
                p,
                save_label,
                ButtonKind::Primary,
                self.can_save().then_some(super::Message::SaveChannel),
            ));
        actions.into()
    }
}

pub fn error_block<'a>(p: Palette, failure: &Failure) -> Element<'a, super::Message> {
    let mut lines = column![error_text(p, failure.message().to_owned())].spacing(2);
    if let Some(guidance) = failure.guidance() {
        lines = lines.push(muted_text(p, guidance));
    }
    lines.into()
}

/// A channel field the agent withholds at Read tier. While `kept`, only the stored display text
/// and a way to replace it show; the redacted text is never an input value.
#[allow(clippy::too_many_arguments)]
fn write_only_field<'a>(
    p: Palette,
    label: &'static str,
    name: &'static str,
    kept: bool,
    stored: Option<&str>,
    value: &str,
    on_input: impl Fn(String) -> super::Message + 'a,
    on_kept: impl Fn(bool) -> super::Message + 'a,
) -> Element<'a, super::Message> {
    if kept {
        let shown = match stored {
            Some(text) if !text.is_empty() => text.to_owned(),
            _ => "set".to_owned(),
        };
        return row![
            text(format!("{label}: {shown}")).size(13).color(p.text),
            small_button(
                p,
                format!("Replace {name}"),
                ButtonKind::Ghost,
                Some(on_kept(false))
            ),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .into();
    }
    let entry = input(p, label, value, on_input);
    let control: Element<'a, super::Message> = if stored.is_some() {
        row![
            entry,
            small_button(
                p,
                format!("Keep stored {name}"),
                ButtonKind::Ghost,
                Some(on_kept(true))
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
    } else {
        entry.into()
    };
    field(p, label, None, control)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored_ntfy() -> ChannelView {
        ChannelView {
            config: ChannelConfig {
                id: "push".into(),
                name: "Push".into(),
                enabled: true,
                kind: ChannelKind::Ntfy {
                    server_url: "https://ntfy.example.com".into(),
                    server_url_set: true,
                    topic: String::new(),
                    topic_set: true,
                },
            },
            secret_set: false,
        }
    }

    fn webhook(secret_set: bool) -> ChannelView {
        ChannelView {
            config: ChannelConfig {
                id: "c1".into(),
                name: "My webhook".into(),
                enabled: true,
                kind: ChannelKind::Webhook,
            },
            secret_set,
        }
    }

    #[test]
    fn an_untouched_secret_is_never_sent() {
        let form = ChannelForm::edit(&webhook(true));
        assert!(form.secret_stored());
        assert_eq!(form.secret_command(), None);
        let saved = form.to_config();
        assert_eq!(saved, webhook(true).config);
    }

    #[test]
    fn a_secret_is_sent_only_once_typed_and_is_cleared_afterwards() {
        let mut form = ChannelForm::edit(&webhook(false));
        form.apply(ChannelEdit::ReplaceSecret(true));
        assert_eq!(form.secret_command(), None);
        form.apply(ChannelEdit::SecretInput(
            "https://example.com/hook?token=secret".into(),
        ));
        assert_eq!(
            form.secret_command(),
            Some(ConfigureCommand::SetChannelSecret {
                channel_id: "c1".into(),
                secret: Secret("https://example.com/hook?token=secret".into()),
            })
        );
        form.clear_secret_input();
        assert_eq!(form.secret_command(), None);
    }

    #[test]
    fn cancelling_a_replacement_discards_what_was_typed() {
        let mut form = ChannelForm::edit(&webhook(true));
        form.apply(ChannelEdit::ReplaceSecret(true));
        form.apply(ChannelEdit::SecretInput("typed".into()));
        form.apply(ChannelEdit::ReplaceSecret(false));
        assert_eq!(form.secret_command(), None);
    }

    #[test]
    fn saving_keeps_stored_values_and_never_sends_the_redacted_text() {
        let form = ChannelForm::edit(&stored_ntfy());
        assert_eq!(
            form.to_config().kind,
            ChannelKind::Ntfy {
                server_url: String::new(),
                server_url_set: true,
                topic: String::new(),
                topic_set: true,
            }
        );
    }

    #[test]
    fn replacing_one_stored_field_leaves_the_other_kept() {
        let mut form = ChannelForm::edit(&stored_ntfy());
        form.apply(ChannelEdit::NtfyTopicKept(false));
        form.apply(ChannelEdit::NtfyTopic("rotated-topic".into()));
        assert_eq!(
            form.to_config().kind,
            ChannelKind::Ntfy {
                server_url: String::new(),
                server_url_set: true,
                topic: "rotated-topic".into(),
                topic_set: false,
            }
        );
    }

    #[test]
    fn going_back_to_the_stored_value_drops_the_replacement() {
        let mut form = ChannelForm::edit(&stored_ntfy());
        form.apply(ChannelEdit::NtfyServerKept(false));
        form.apply(ChannelEdit::NtfyServer("https://x.example".into()));
        form.apply(ChannelEdit::NtfyServerKept(true));
        assert_eq!(
            form.to_config().kind,
            ChannelKind::Ntfy {
                server_url: String::new(),
                server_url_set: true,
                topic: String::new(),
                topic_set: true,
            }
        );
    }

    fn stored_smtp() -> ChannelView {
        ChannelView {
            config: ChannelConfig {
                id: "mail".into(),
                name: "Mail".into(),
                enabled: true,
                kind: ChannelKind::Smtp {
                    host: "smtp.example.com".into(),
                    port: 587,
                    tls: SmtpTls::StartTls,
                    username: None,
                    username_set: true,
                    from: "a@example.com".into(),
                    to: vec!["b@example.com".into()],
                },
            },
            secret_set: true,
        }
    }

    #[test]
    fn a_stored_smtp_username_is_kept_or_deliberately_cleared() {
        let kept = ChannelForm::edit(&stored_smtp());
        assert_eq!(kept.to_config(), stored_smtp().config);

        let mut cleared = ChannelForm::edit(&stored_smtp());
        cleared.apply(ChannelEdit::SmtpUsernameKept(false));
        let ChannelKind::Smtp {
            username,
            username_set,
            ..
        } = cleared.to_config().kind
        else {
            panic!("kind changed");
        };
        assert_eq!(username, None);
        assert!(!username_set);
    }

    #[test]
    fn smtp_text_fields_are_parsed_when_the_config_is_built() {
        let mut form = ChannelForm::edit(&stored_smtp());
        form.apply(ChannelEdit::SmtpUsernameKept(false));
        form.apply(ChannelEdit::SmtpUsername("  me  ".into()));
        form.apply(ChannelEdit::SmtpPort("465".into()));
        form.apply(ChannelEdit::SmtpTo(" a@x.io, ,b@x.io ".into()));
        let ChannelKind::Smtp {
            username, port, to, ..
        } = form.to_config().kind
        else {
            panic!("kind changed");
        };
        assert_eq!(username.as_deref(), Some("me"));
        assert_eq!(port, 465);
        assert_eq!(to, vec!["a@x.io".to_owned(), "b@x.io".to_owned()]);

        form.apply(ChannelEdit::SmtpPort("abc".into()));
        assert!(!form.can_save());
    }

    #[test]
    fn only_a_new_channel_can_change_kind() {
        let mut existing = ChannelForm::edit(&webhook(false));
        existing.apply(ChannelEdit::Kind(ChannelKindTag::Slack));
        assert_eq!(existing.tag(), ChannelKindTag::Webhook);

        let mut fresh = ChannelForm::blank();
        fresh.apply(ChannelEdit::Kind(ChannelKindTag::Slack));
        assert_eq!(fresh.tag(), ChannelKindTag::Slack);
        assert!(fresh.is_new());
    }
}
