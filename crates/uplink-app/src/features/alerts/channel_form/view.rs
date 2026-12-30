//! Channel editor rendering.

use iced::widget::{column, container, row, text};
use iced::{Alignment, Element};
use uplink_proto::alerts::{ChannelKind, SmtpTls};

use super::super::channel_kinds::{ChannelKindTag, SMTP_TLS_OPTIONS};
use super::super::client::Failure;
use super::super::rule_kinds::Choice;
use super::PORT_INVALID;
use super::{ChannelEdit, ChannelForm};
use crate::kit::dropdown::dropdown;
use crate::kit::form::{
    action_button, error_text, field, input, muted_text, small_button, switch, warning_text,
};
use crate::kit::panel::Section;
use crate::theme::{ButtonKind, Palette};

const LOCAL_MAIL_SERVER: &str = "Allow a mail server on my local network";
const PASSWORD_REMOVED: &str = "Saving removes the saved password, because the server, port, encryption or username changed. Type it again here if the server needs a sign-in, and save before sending a test.";
const TOKEN_REMOVED: &str = "Saving removes the saved access token, because the server address changed. If the new server needs a token, type it here and save before sending a test.";
const LOCAL_MAIL_SERVER_HELP: &str = "For a server at an address such as 192.168.x.x or 10.x.x.x. A server on this computer always works. Default: off.";

impl ChannelForm {
    pub fn view<'a>(
        &'a self,
        p: Palette,
        wrap: fn(ChannelEdit) -> super::super::Message,
    ) -> Element<'a, super::super::Message> {
        let mut body = column![
            field(
                p,
                "Name",
                None,
                input(
                    p,
                    "Channel name",
                    &self.channel.draft().name,
                    move |v| wrap(ChannelEdit::Name(v))
                )
            ),
            row![
                switch(p, "Channel is on", self.channel.draft().enabled, move |v| {
                    wrap(ChannelEdit::Enabled(v))
                }),
                self.kind_picker(p, wrap),
            ]
            .spacing(24)
            .align_y(Alignment::Center),
        ]
        .spacing(12);

        if let Some(problem) = &self.problem {
            body = body.push(warning_text(p, problem));
        }
        body = match &self.channel.draft().kind {
            ChannelKind::Ntfy {
                server_url,
                server_url_set,
                topic,
                topic_set,
            } => body
                .push(write_only_field(
                    p,
                    "Server address",
                    "server address",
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
                "Server address",
                "server address",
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
                allow_private_networks,
                ..
            } => body
                .push(
                    row![
                        field(
                            p,
                            "Mail server",
                            None,
                            input(p, "smtp.example.com", host, move |v| wrap(
                                ChannelEdit::SmtpHost(v)
                            ))
                        ),
                        container(field(
                            p,
                            "Port (usually 587)",
                            None,
                            input(p, "587", &self.port_text, move |v| wrap(
                                ChannelEdit::SmtpPort(v)
                            ))
                        ))
                        .width(90),
                        container(field(
                            p,
                            "Encryption",
                            None,
                            dropdown(
                                p,
                                SMTP_TLS_OPTIONS,
                                SMTP_TLS_OPTIONS.iter().copied().find(|c| c.value == *tls),
                                move |c: Choice<SmtpTls>| wrap(ChannelEdit::SmtpTls(c.value)),
                            )
                            .text_size(13)
                            .padding([6, 10])
                        ))
                        .width(260),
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
                    "Send from",
                    None,
                    input(p, "uplink@example.com", from, move |v| {
                        wrap(ChannelEdit::SmtpFrom(v))
                    }),
                ))
                .push(field(
                    p,
                    "Send to (separate several with commas)",
                    None,
                    input(p, "me@example.com", &self.to_text, move |v| {
                        wrap(ChannelEdit::SmtpTo(v))
                    }),
                ))
                .push(switch(
                    p,
                    LOCAL_MAIL_SERVER,
                    *allow_private_networks,
                    move |v| wrap(ChannelEdit::SmtpLocalNetwork(v)),
                ))
                .push(muted_text(p, LOCAL_MAIL_SERVER_HELP)),
            _ => body,
        };
        if self.tag() == ChannelKindTag::Smtp && !self.port_is_valid() {
            body = body.push(error_text(p, PORT_INVALID));
        }
        if self.tag().has_secret() {
            body = body.push(Section::new("Credentials", self.secret_section(p, wrap)).view(p));
        }
        if let Some(error) = self.error().filter(|e| inline_failure(e)) {
            body = body.push(error_block(p, error));
        }
        crate::kit::modal::body(p, body)
    }

    fn kind_picker<'a>(
        &'a self,
        p: Palette,
        wrap: fn(ChannelEdit) -> super::super::Message,
    ) -> Element<'a, super::super::Message> {
        let picker = dropdown(
            p,
            ChannelKindTag::ALL,
            Some(self.tag()),
            move |tag: ChannelKindTag| wrap(ChannelEdit::Kind(tag)),
        )
        .text_size(13)
        .padding([6, 10]);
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
        wrap: fn(ChannelEdit) -> super::super::Message,
    ) -> Element<'a, super::super::Message> {
        let label = self.tag().secret_label();
        let outdated = self.secret_outdated();
        let control: Element<'a, super::super::Message> = if self.is_new || outdated {
            // No save button of its own here: it would store the secret for
            // the server still saved.
            let entry = input(p, label, &self.secret_input, move |v| {
                wrap(ChannelEdit::SecretInput(v))
            })
            .secure(true);
            if outdated && self.secret_set {
                let removed = match self.tag() {
                    ChannelKindTag::Smtp => PASSWORD_REMOVED,
                    _ => TOKEN_REMOVED,
                };
                column![warning_text(p, removed), entry].spacing(4).into()
            } else {
                entry.into()
            }
        } else if !self.replacing_secret {
            row![
                text(format!(
                    "{}: {}",
                    capitalize(self.tag().secret_noun()),
                    if self.secret_set {
                        "saved"
                    } else {
                        "not saved yet"
                    }
                ))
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
                "Saving...".to_owned()
            } else {
                format!("Save {}", self.tag().secret_noun())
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
                    can_save.then_some(super::super::Message::SaveChannelSecret)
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
            if let Some(error) = self.secret_error.as_ref().filter(|e| inline_failure(e)) {
                stack = stack.push(error_text(p, error.message().to_owned()));
            }
            stack.into()
        };
        field(p, label, None, control)
    }

    /// Footer actions for the modal.
    pub fn footer<'a>(&'a self, p: Palette) -> Element<'a, super::super::Message> {
        let save_label = if self.is_saving() {
            "Saving..."
        } else {
            "Save channel"
        };
        let mut actions = row![].spacing(8).align_y(Alignment::Center);
        if !self.is_new {
            let test_label = if self.testing {
                "Sending test..."
            } else {
                "Send test notification"
            };
            actions = actions.push(action_button(
                p,
                test_label,
                ButtonKind::Ghost,
                (!self.testing && !self.secret_outdated())
                    .then_some(super::super::Message::TestChannel),
            ));
        }
        actions = actions
            .push(crate::kit::form::spacer())
            .push(action_button(
                p,
                "Cancel",
                ButtonKind::Ghost,
                Some(super::super::Message::CloseChannelForm),
            ))
            .push(action_button(
                p,
                save_label,
                ButtonKind::Primary,
                self.can_save()
                    .then_some(super::super::Message::SaveChannel),
            ));
        actions.into()
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Only service-written rejections belong next to the fields; denials and transport errors
/// arrive as toasts.
pub fn inline_failure(failure: &Failure) -> bool {
    matches!(failure, Failure::Rejected { .. })
}

pub fn error_block<'a>(p: Palette, failure: &Failure) -> Element<'a, super::super::Message> {
    column![error_text(p, failure.message())].spacing(2).into()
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
    on_input: impl Fn(String) -> super::super::Message + 'a,
    on_kept: impl Fn(bool) -> super::super::Message + 'a,
) -> Element<'a, super::super::Message> {
    if kept {
        let shown = match stored {
            Some(text) if !text.is_empty() => text.to_owned(),
            _ => "saved".to_owned(),
        };
        return row![
            text(format!("{label}: {shown}")).size(13).color(p.text),
            small_button(
                p,
                format!("Replace saved {name}"),
                ButtonKind::Ghost,
                Some(on_kept(false))
            ),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .into();
    }
    let entry = input(p, label, value, on_input);
    let control: Element<'a, super::super::Message> = if stored.is_some() {
        row![
            entry,
            small_button(
                p,
                format!("Keep saved {name}"),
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
