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
        problem: None,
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
        problem: None,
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
                allow_private_networks: false,
            },
        },
        secret_set: true,
        problem: None,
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
fn the_port_must_be_between_1_and_65535() {
    let mut form = ChannelForm::edit(&stored_smtp());
    for (text, valid) in [
        ("1", true),
        ("65535", true),
        (" 587 ", true),
        ("0", false),
        ("65536", false),
        ("-1", false),
        ("", false),
    ] {
        form.apply(ChannelEdit::SmtpPort(text.into()));
        assert_eq!(form.port_is_valid(), valid, "{text:?}");
    }
    assert_eq!(
        super::PORT_INVALID,
        "Port must be a number from 1 to 65535."
    );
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

#[test]
fn a_new_address_channel_cannot_save_without_its_address() {
    for tag in [
        ChannelKindTag::Webhook,
        ChannelKindTag::Discord,
        ChannelKindTag::Slack,
    ] {
        let mut form = ChannelForm::blank();
        form.apply(ChannelEdit::Kind(tag));
        assert!(!form.can_save());
        form.apply(ChannelEdit::SecretInput("https://example.com/hook".into()));
        assert!(form.can_save());
    }
}

#[test]
fn optional_credentials_and_existing_channels_save_without_a_secret() {
    for tag in [ChannelKindTag::Ntfy, ChannelKindTag::Gotify] {
        let mut form = ChannelForm::blank();
        form.apply(ChannelEdit::Kind(tag));
        assert!(form.can_save());
    }
    assert!(ChannelForm::edit(&webhook(true)).can_save());
}

#[test]
fn a_mail_server_on_the_local_network_is_a_choice_that_starts_off() {
    let allowed = |form: &ChannelForm| {
        matches!(
            form.to_config().kind,
            ChannelKind::Smtp {
                allow_private_networks: true,
                ..
            }
        )
    };
    let mut form = ChannelForm::blank();
    form.apply(ChannelEdit::Kind(ChannelKindTag::Smtp));
    assert!(!allowed(&form));
    form.apply(ChannelEdit::SmtpLocalNetwork(true));
    assert!(allowed(&form));

    let mut view = stored_smtp();
    view.config = form.to_config();
    let mut stored = ChannelForm::edit(&view);
    assert!(allowed(&stored), "an edit keeps the stored choice");
    stored.apply(ChannelEdit::SmtpLocalNetwork(false));
    assert!(!allowed(&stored));
}

/// A channel the service refuses to use opens with the reason, and encryption
/// can be turned on.
#[test]
fn a_failing_mail_channel_shows_the_reason_and_stays_editable() {
    let mut view = stored_smtp();
    if let ChannelKind::Smtp { tls, .. } = &mut view.config.kind {
        *tls = SmtpTls::None;
    }
    view.problem = Some("Turn on encryption.".into());
    let mut form = ChannelForm::edit(&view);
    assert_eq!(form.problem.as_deref(), Some("Turn on encryption."));
    assert!(form.can_save());

    form.apply(ChannelEdit::SmtpTls(SmtpTls::StartTls));
    assert_eq!(form.to_config(), stored_smtp().config);

    form.refresh_from(&stored_smtp());
    assert_eq!(form.problem, None);
}

#[test]
fn a_changed_server_or_account_asks_for_the_mail_password_again() {
    for (edit, outdated) in [
        (ChannelEdit::SmtpHost("mail.example.org".into()), true),
        (ChannelEdit::SmtpHost("SMTP.example.com.".into()), false),
        (ChannelEdit::SmtpPort("465".into()), true),
        (ChannelEdit::SmtpPort("587".into()), false),
        (ChannelEdit::SmtpTls(SmtpTls::None), true),
        (ChannelEdit::SmtpTls(SmtpTls::Implicit), false),
        (ChannelEdit::SmtpUsernameKept(false), true),
        (ChannelEdit::SmtpTo("c@example.com".into()), false),
        (ChannelEdit::Name("Other".into()), false),
    ] {
        let mut form = ChannelForm::edit(&stored_smtp());
        form.apply(edit.clone());
        assert_eq!(form.secret_outdated(), outdated, "{edit:?}");
    }
}

#[test]
fn a_saved_server_change_needs_no_second_password() {
    let mut form = ChannelForm::edit(&stored_smtp());
    form.apply(ChannelEdit::SmtpHost("mail.example.org".into()));
    form.begin_save();
    form.finish_save(Ok(()));
    assert!(!form.secret_outdated());
}

#[test]
fn a_changed_server_asks_for_the_access_token_again() {
    let gotify = ChannelView {
        config: ChannelConfig {
            kind: ChannelKind::Gotify {
                server_url: "https://ntfy.example.com".into(),
                server_url_set: true,
            },
            ..stored_ntfy().config
        },
        ..stored_ntfy()
    };
    for (server_url, outdated) in [
        ("https://other.example.com", true),
        ("https://ntfy.example.com:8443", true),
        ("http://ntfy.example.com", true),
        ("https://NTFY.example.com./relay", false),
    ] {
        for (view, kept, typed) in [
            (
                stored_ntfy(),
                ChannelEdit::NtfyServerKept(false),
                ChannelEdit::NtfyServer(server_url.into()),
            ),
            (
                gotify.clone(),
                ChannelEdit::GotifyServerKept(false),
                ChannelEdit::GotifyServer(server_url.into()),
            ),
        ] {
            let mut form = ChannelForm::edit(&view);
            form.apply(kept);
            form.apply(typed);
            assert_eq!(form.secret_outdated(), outdated, "{server_url}");
            form.begin_save();
            form.finish_save(Ok(()));
            assert!(!form.secret_outdated(), "asked once: {server_url}");
        }
    }

    let mut form = ChannelForm::edit(&stored_ntfy());
    form.apply(ChannelEdit::NtfyTopicKept(false));
    form.apply(ChannelEdit::NtfyTopic("other".into()));
    assert!(!form.secret_outdated(), "the topic is not the server");
}
